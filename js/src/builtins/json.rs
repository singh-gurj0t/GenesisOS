//! JSON: `parse` (without recursion, so deep nesting can't overflow the
//! stack; with a reviver) and `stringify` (replacer, indentation, toJSON,
//! cycles caught).

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::{arg, method};
use crate::interp::{Interp, Thrown};
use crate::number;
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

/// How deeply `stringify` may nest.
const MAX_DEPTH: usize = 2000;

struct Parser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    at: usize,
}

enum Open {
    Array(Vec<Value>),
    Object(Obj, Option<PropKey>),
}

impl<'a> Parser<'a> {
    fn space(&mut self) {
        while let Some(&b) = self.bytes.get(self.at) {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                self.at += 1;
            } else {
                break;
            }
        }
    }

    fn error<T>(&self, interp: &Interp) -> Thrown<T> {
        let what = match self.text[self.at.min(self.text.len())..].chars().next() {
            Some(c) => format!("Unexpected token '{c}', \"{}\" is not valid JSON", preview(self.text)),
            None => String::from("Unexpected end of JSON input"),
        };
        interp.throw("SyntaxError", what)
    }

    fn string(&mut self, interp: &Interp) -> Thrown<JsStr> {
        self.at += 1;
        let start = self.at;
        while let Some(&b) = self.bytes.get(self.at) {
            match b {
                b'"' => {
                    let s = JsStr::new(&self.text[start..self.at]);
                    self.at += 1;
                    return Ok(s);
                }
                b'\\' => break,
                0..=0x1F => return self.error(interp),
                _ => self.at += 1,
            }
        }
        let mut out = String::from(&self.text[start..self.at]);
        let mut high: Option<u32> = None;
        loop {
            let Some(&b) = self.bytes.get(self.at) else { return self.error(interp) };
            match b {
                b'"' => {
                    self.at += 1;
                    if high.is_some() {
                        out.push('\u{FFFD}');
                    }
                    return Ok(JsStr::from_string(out));
                }
                b'\\' => {
                    self.at += 1;
                    let Some(&e) = self.bytes.get(self.at) else { return self.error(interp) };
                    self.at += 1;
                    let c = match e {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{C}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let hex = self.text.get(self.at..self.at + 4).unwrap_or("");
                            let Ok(u) = u32::from_str_radix(hex, 16) else { return self.error(interp) };
                            if hex.len() != 4 {
                                return self.error(interp);
                            }
                            self.at += 4;
                            if (0xD800..0xDC00).contains(&u) {
                                if high.is_some() {
                                    out.push('\u{FFFD}');
                                }
                                high = Some(u);
                                continue;
                            }
                            if (0xDC00..0xE000).contains(&u) {
                                match high.take() {
                                    Some(h) => out.push(char::from_u32(0x10000 + ((h - 0xD800) << 10) + (u - 0xDC00)).unwrap_or('\u{FFFD}')),
                                    None => out.push('\u{FFFD}'),
                                }
                                continue;
                            }
                            char::from_u32(u).unwrap_or('\u{FFFD}')
                        }
                        _ => return self.error(interp),
                    };
                    if high.take().is_some() {
                        out.push('\u{FFFD}');
                    }
                    out.push(c);
                }
                0..=0x1F => return self.error(interp),
                _ => {
                    if high.take().is_some() {
                        out.push('\u{FFFD}');
                    }
                    let c = self.text[self.at..].chars().next().unwrap();
                    out.push(c);
                    self.at += c.len_utf8();
                }
            }
        }
    }

    fn number(&mut self, interp: &Interp) -> Thrown<f64> {
        let start = self.at;
        if self.bytes.get(self.at) == Some(&b'-') {
            self.at += 1;
        }
        match self.bytes.get(self.at) {
            Some(b'0') => self.at += 1,
            Some(b'1'..=b'9') => {
                while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
                    self.at += 1;
                }
            }
            _ => return self.error(interp),
        }
        if self.bytes.get(self.at) == Some(&b'.') {
            self.at += 1;
            if !self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
                return self.error(interp);
            }
            while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
                self.at += 1;
            }
        }
        if matches!(self.bytes.get(self.at), Some(b'e' | b'E')) {
            self.at += 1;
            if matches!(self.bytes.get(self.at), Some(b'+' | b'-')) {
                self.at += 1;
            }
            if !self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
                return self.error(interp);
            }
            while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
                self.at += 1;
            }
        }
        Ok(self.text[start..self.at].parse::<f64>().unwrap_or(f64::NAN))
    }

    fn word(&mut self, word: &str, interp: &Interp) -> Thrown<()> {
        if self.text[self.at..].starts_with(word) {
            self.at += word.len();
            Ok(())
        } else {
            self.error(interp)
        }
    }

    /// The whole text's value.
    fn parse(&mut self, interp: &mut Interp) -> Thrown<Value> {
        let mut stack: Vec<Open> = Vec::new();
        loop {
            self.space();
            // A value.
            let value = match self.bytes.get(self.at) {
                Some(b'{') => {
                    self.at += 1;
                    self.space();
                    let o = interp.object();
                    interp.gc_track(&o);
                    if self.bytes.get(self.at) == Some(&b'}') {
                        self.at += 1;
                        Value::Object(o)
                    } else {
                        stack.push(Open::Object(o, None));
                        self.key(interp, &mut stack)?;
                        continue;
                    }
                }
                Some(b'[') => {
                    self.at += 1;
                    self.space();
                    if self.bytes.get(self.at) == Some(&b']') {
                        self.at += 1;
                        interp.array(Vec::new())
                    } else {
                        stack.push(Open::Array(Vec::new()));
                        continue;
                    }
                }
                Some(b'"') => Value::String(self.string(interp)?),
                Some(b't') => {
                    self.word("true", interp)?;
                    Value::Bool(true)
                }
                Some(b'f') => {
                    self.word("false", interp)?;
                    Value::Bool(false)
                }
                Some(b'n') => {
                    self.word("null", interp)?;
                    Value::Null
                }
                Some(b'-' | b'0'..=b'9') => Value::Number(self.number(interp)?),
                _ => return self.error(interp),
            };
            // Where it goes, and what comes after.
            let mut value = value;
            loop {
                match stack.last_mut() {
                    None => {
                        self.space();
                        if self.at < self.bytes.len() {
                            return self.error(interp);
                        }
                        return Ok(value);
                    }
                    Some(Open::Array(items)) => {
                        items.push(value);
                        self.space();
                        match self.bytes.get(self.at) {
                            Some(b',') => {
                                self.at += 1;
                                break;
                            }
                            Some(b']') => {
                                self.at += 1;
                                let Some(Open::Array(items)) = stack.pop() else { unreachable!() };
                                let a = interp.array_obj(items);
                                interp.gc_track(&a);
                                value = Value::Object(a);
                            }
                            _ => return self.error(interp),
                        }
                    }
                    Some(Open::Object(o, key)) => {
                        let k = key.take().unwrap();
                        o.borrow_mut().define_own(k, value, shape::DEFAULT);
                        self.space();
                        match self.bytes.get(self.at) {
                            Some(b',') => {
                                self.at += 1;
                                self.key(interp, &mut stack)?;
                                break;
                            }
                            Some(b'}') => {
                                self.at += 1;
                                let Some(Open::Object(o, _)) = stack.pop() else { unreachable!() };
                                value = Value::Object(o);
                            }
                            _ => return self.error(interp),
                        }
                    }
                }
            }
        }
    }

    /// An object's next key and its colon.
    fn key(&mut self, interp: &Interp, stack: &mut [Open]) -> Thrown<()> {
        self.space();
        if self.bytes.get(self.at) != Some(&b'"') {
            return self.error(interp);
        }
        let k = self.string(interp)?;
        self.space();
        if self.bytes.get(self.at) != Some(&b':') {
            return self.error(interp);
        }
        self.at += 1;
        if let Some(Open::Object(_, key)) = stack.last_mut() {
            *key = Some(PropKey::from_js(&k));
        }
        Ok(())
    }
}

fn preview(text: &str) -> String {
    if text.len() <= 30 { String::from(text) } else { format!("{}...", &text[..text.char_indices().nth(27).map_or(text.len(), |(i, _)| i)]) }
}

/// JSON.parse's text into a value.
pub fn parse(interp: &mut Interp, text: &str) -> Thrown<Value> {
    Parser { text, bytes: text.as_bytes(), at: 0 }.parse(interp)
}

fn revive(interp: &mut Interp, holder: &Value, key: PropKey, reviver: &Value) -> Thrown<Value> {
    let value = interp.get_key(holder, &key)?;
    if let Value::Object(o) = &value {
        let is_array = matches!(o.borrow().kind, Kind::Array(_));
        let keys: Vec<PropKey> = if is_array {
            let n = interp.length_of(&value)?;
            (0..n as u32).map(PropKey::Index).collect()
        } else {
            super::object::enumerable_keys(interp, o)?
        };
        for k in keys {
            let v = revive(interp, &value, k.clone(), reviver)?;
            if v.is_undefined() {
                interp.delete_key(o, &k)?;
            } else {
                interp.create_data_property(o, k, v)?;
            }
        }
    }
    interp.call(reviver, holder.clone(), vec![key.to_value(), value])
}

pub fn quote(text: &str, out: &mut String) {
    out.push('"');
    let mut start = 0;
    let bytes = text.as_bytes();
    for (i, &b) in bytes.iter().enumerate() {
        let escape = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            b'\n' => "\\n",
            b'\r' => "\\r",
            b'\t' => "\\t",
            0x08 => "\\b",
            0x0C => "\\f",
            0..=0x1F => "",
            _ => continue,
        };
        out.push_str(&text[start..i]);
        if escape.is_empty() {
            out.push_str(&format!("\\u{b:04x}"));
        } else {
            out.push_str(escape);
        }
        start = i + 1;
    }
    out.push_str(&text[start..]);
    out.push('"');
}

struct Stringifier {
    replacer: Value,
    allowed: Option<Vec<PropKey>>,
    gap: String,
    stack: Vec<Obj>,
}

impl Stringifier {
    /// Writes `holder[key]`'s JSON; returns false if it's left out
    /// (undefined, a function, a symbol).
    fn property(&mut self, interp: &mut Interp, holder: &Value, key: &PropKey, value: Value, indent: &str, out: &mut String) -> Thrown<bool> {
        let mut value = value;
        if let Value::Object(_) | Value::BigInt(_) = &value {
            let to_json = interp.get(&value, "toJSON")?;
            if to_json.is_callable() {
                value = interp.call(&to_json, value.clone(), vec![key.to_value()])?;
            }
        }
        if self.replacer.is_callable() {
            value = interp.call(&self.replacer, holder.clone(), vec![key.to_value(), value])?;
        }
        // Boxed primitives count as their values.
        if let Value::Object(o) = &value {
            let inner = match &o.borrow().kind {
                Kind::Boxed(v @ (Value::Number(_) | Value::String(_) | Value::Bool(_) | Value::BigInt(_))) => Some(v.clone()),
                _ => None,
            };
            if let Some(inner) = inner {
                value = match inner {
                    Value::Number(_) => Value::Number(interp.to_number(&value)?),
                    Value::String(_) => Value::String(interp.to_string(&value)?),
                    other => other,
                };
            }
        }
        match &value {
            Value::Null => out.push_str("null"),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Number(n) => {
                if n.is_finite() {
                    out.push_str(&number::to_string(*n));
                } else {
                    out.push_str("null");
                }
            }
            Value::String(s) => quote(s, out),
            Value::BigInt(_) => return interp.type_error("Do not know how to serialize a BigInt"),
            Value::Undefined | Value::Symbol(_) => return Ok(false),
            Value::Object(o) => {
                if o.is_callable() {
                    return Ok(false);
                }
                if self.stack.iter().any(|s| s.same(o)) {
                    return interp.type_error("Converting circular structure to JSON");
                }
                if self.stack.len() > MAX_DEPTH {
                    return interp.throw("RangeError", "Maximum call stack size exceeded");
                }
                self.stack.push(o.clone());
                let inner = format!("{indent}{}", self.gap);
                let is_array = matches!(o.borrow().kind, Kind::Array(_)) || super::proxy::is_array_proxy(o);
                if is_array {
                    let n = interp.length_of(&value)?;
                    if n == 0 {
                        out.push_str("[]");
                    } else {
                        out.push('[');
                        for k in 0..n {
                            if k > 0 {
                                out.push(',');
                            }
                            if !self.gap.is_empty() {
                                out.push('\n');
                                out.push_str(&inner);
                            }
                            let key = PropKey::Index(k as u32);
                            let item = interp.get_key(&value, &key)?;
                            if !self.property(interp, &value, &key, item, &inner, out)? {
                                out.push_str("null");
                            }
                        }
                        if !self.gap.is_empty() {
                            out.push('\n');
                            out.push_str(indent);
                        }
                        out.push(']');
                    }
                } else {
                    let keys = match &self.allowed {
                        Some(list) => list.clone(),
                        None => super::object::enumerable_keys(interp, o)?,
                    };
                    out.push('{');
                    let mut first = true;
                    for k in keys {
                        let item = interp.get_key(&value, &k)?;
                        let mark = out.len();
                        if !first {
                            out.push(',');
                        }
                        if !self.gap.is_empty() {
                            out.push('\n');
                            out.push_str(&inner);
                        }
                        let name = match &k {
                            PropKey::Index(i) => format!("{i}"),
                            PropKey::Str(s) => String::from(s.as_str()),
                            PropKey::Sym(_) => continue,
                        };
                        quote(&name, out);
                        out.push(':');
                        if !self.gap.is_empty() {
                            out.push(' ');
                        }
                        if self.property(interp, &value, &k, item, &inner, out)? {
                            first = false;
                        } else {
                            out.truncate(mark);
                        }
                    }
                    if !first && !self.gap.is_empty() {
                        out.push('\n');
                        out.push_str(indent);
                    }
                    out.push('}');
                }
                self.stack.pop();
            }
        }
        Ok(true)
    }
}

/// JSON.stringify(value, replacer, space); None for undefined.
pub fn stringify(interp: &mut Interp, value: &Value, replacer: &Value, space: &Value) -> Thrown<Option<String>> {
    let mut allowed = None;
    if let Value::Object(r) = replacer
        && !r.is_callable()
        && matches!(r.borrow().kind, Kind::Array(_))
    {
        let mut list: Vec<PropKey> = Vec::new();
        for item in super::array::elements(interp, replacer)? {
            let key = match &item {
                Value::String(s) => Some(PropKey::from_js(s)),
                Value::Number(_) => Some(interp.to_property_key(&item)?),
                Value::Object(o) if matches!(o.borrow().kind, Kind::Boxed(Value::String(_) | Value::Number(_))) => {
                    let s = interp.to_string(&item)?;
                    Some(PropKey::from_js(&s))
                }
                _ => None,
            };
            if let Some(k) = key
                && !list.contains(&k)
            {
                list.push(k);
            }
        }
        allowed = Some(list);
    }
    let space = match space {
        Value::Object(o) => match &o.borrow().kind {
            Kind::Boxed(v) => v.clone(),
            _ => space.clone(),
        },
        other => other.clone(),
    };
    let gap = match &space {
        Value::Number(n) => " ".repeat(n.clamp(0.0, 10.0) as usize),
        Value::String(s) => s.chars().take(10).collect(),
        _ => String::new(),
    };
    let mut s = Stringifier { replacer: if replacer.is_callable() { replacer.clone() } else { Value::Undefined }, allowed, gap, stack: Vec::new() };
    let holder = interp.object();
    holder.define("", value.clone(), true);
    let mut out = String::new();
    let written = s.property(interp, &Value::Object(holder), &PropKey::Str(JsStr::empty()), value.clone(), "", &mut out)?;
    Ok(written.then_some(out))
}

pub fn install(interp: &mut Interp) {
    let json = interp.object();
    method(interp, &json, "parse", 2, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        let value = parse(i, &text)?;
        let reviver = arg(a, 1);
        if reviver.is_callable() {
            let root = i.object();
            root.define("", value, true);
            return revive(i, &Value::Object(root), PropKey::Str(JsStr::empty()), &reviver);
        }
        Ok(value)
    });
    method(interp, &json, "stringify", 3, |i, _, a| match stringify(i, &arg(a, 0), &arg(a, 1), &arg(a, 2))? {
        Some(text) => Ok(Value::string(text)),
        None => Ok(Value::Undefined),
    });
    method(interp, &json, "rawJSON", 1, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        let o = Obj::new(None, Kind::Plain);
        o.define("rawJSON", Value::String(text), true);
        o.borrow_mut().flags = FROZEN | SEALED;
        Ok(Value::Object(o))
    });
    method(interp, &json, "isRawJSON", 1, |_, _, _| Ok(Value::Bool(false)));
    json.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("JSON"), shape::CONFIGURABLE);
    interp.global.define("JSON", Value::Object(json), false);
}
