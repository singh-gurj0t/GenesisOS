//! String: `String(x)`, `fromCharCode`, `fromCodePoint`, `raw`, and the
//! prototype's methods (indexes count UTF-16 units, as JavaScript does).
//! `match`, `replace`, `search`, `split` and `matchAll` hand regular
//! expressions to their `Symbol.match`... methods.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::{arg, method, method_sym, relative};
use crate::interp::{Interp, Thrown};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

/// `this` as a string (TypeError for null and undefined).
pub fn this_string(interp: &mut Interp, this: &Value, name: &str) -> Thrown<JsStr> {
    match this {
        Value::String(s) => Ok(s.clone()),
        Value::Undefined | Value::Null => interp.type_error(alloc::format!("String.prototype.{name} called on null or undefined")),
        other => interp.to_string(other),
    }
}

pub fn is_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

fn is_regexp(interp: &mut Interp, v: &Value) -> Thrown<bool> {
    let Value::Object(o) = v else { return Ok(false) };
    let m = interp.get_key(v, &PropKey::Sym(interp.sym.match_.clone()))?;
    if !m.is_undefined() {
        return Ok(crate::interp::truthy(&m));
    }
    Ok(matches!(o.borrow().kind, Kind::RegExp(_)))
}

/// GetSubstitution: a replacement template's `$&`, `$1`, `$<name>`...
pub fn expand(template: &str, matched: &str, position: usize, text: &JsStr, groups: &[Value], named: &Value, interp: &mut Interp) -> Thrown<String> {
    if !template.contains('$') {
        return Ok(String::from(template));
    }
    let mut out = String::new();
    let chars: Vec<char> = template.chars().collect();
    let m = groups.len();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c != '$' || i + 1 >= chars.len() {
            out.push(c);
            i += 1;
            continue;
        }
        let next = chars[i + 1];
        match next {
            '$' => {
                out.push('$');
                i += 2;
            }
            '&' => {
                out.push_str(matched);
                i += 2;
            }
            '`' => {
                out.push_str(&text.slice16(0, position));
                i += 2;
            }
            '\'' => {
                let end = position + crate::string::length16(matched);
                out.push_str(&text.slice16(end, text.len16()));
                i += 2;
            }
            '0'..='9' => {
                let d1 = next.to_digit(10).unwrap() as usize;
                let two = chars.get(i + 2).and_then(|c| c.to_digit(10)).map(|d2| d1 * 10 + d2 as usize);
                let (n, used) = match two {
                    Some(n) if n >= 1 && n <= m => (n, 3),
                    _ => (d1, 2),
                };
                if n >= 1 && n <= m {
                    if let Value::String(s) = &groups[n - 1] {
                        out.push_str(s);
                    }
                    i += used;
                } else {
                    out.push('$');
                    i += 1;
                }
            }
            '<' if !named.is_undefined() => {
                let close = chars[i + 2..].iter().position(|&c| c == '>');
                match close {
                    Some(len) => {
                        let name: String = chars[i + 2..i + 2 + len].iter().collect();
                        let v = interp.get(named, &name)?;
                        if !v.is_undefined() {
                            out.push_str(&interp.to_string(&v)?);
                        }
                        i += 3 + len;
                    }
                    None => {
                        out.push('$');
                        i += 1;
                    }
                }
            }
            _ => {
                out.push('$');
                i += 1;
            }
        }
    }
    Ok(out)
}

fn pad(interp: &mut Interp, this: &Value, args: &[Value], start: bool) -> Thrown<Value> {
    let s = this_string(interp, this, if start { "padStart" } else { "padEnd" })?;
    let target = interp.to_length(&arg(args, 0))?;
    let filler = match arg(args, 1) {
        Value::Undefined => JsStr::new(" "),
        v => interp.to_string(&v)?,
    };
    let len = s.len16();
    if target <= len || filler.is_empty() {
        return Ok(Value::String(s));
    }
    let need = target - len;
    let mut fill: Vec<u16> = Vec::with_capacity(need);
    let units = filler.units16();
    while fill.len() < need {
        fill.extend(units.iter().take(need - fill.len()));
    }
    let fill = JsStr::from_units(&fill);
    Ok(Value::String(if start { JsStr::concat(&fill, &s) } else { JsStr::concat(&s, &fill) }))
}

fn replace_string(interp: &mut Interp, s: &JsStr, pattern: &JsStr, replacement: &Value, all: bool) -> Thrown<Value> {
    let functional = replacement.is_callable();
    let template = if functional { JsStr::empty() } else { interp.to_string(replacement)? };
    let mut positions = Vec::new();
    let step = pattern.len16().max(1);
    let mut from = 0;
    while let Some(p) = s.index_of(pattern, from) {
        positions.push(p);
        if !all {
            break;
        }
        from = p + step;
        if from > s.len16() {
            break;
        }
    }
    if positions.is_empty() {
        return Ok(Value::String(s.clone()));
    }
    let mut out = String::new();
    let mut last = 0;
    for p in positions {
        out.push_str(&s.slice16(last, p));
        let piece = if functional {
            let r = interp.call(replacement, Value::Undefined, vec![Value::String(pattern.clone()), Value::Number(p as f64), Value::String(s.clone())])?;
            String::from(interp.to_string(&r)?.as_str())
        } else {
            expand(&template, pattern, p, s, &[], &Value::Undefined, interp)?
        };
        out.push_str(&piece);
        last = p + pattern.len16();
    }
    out.push_str(&s.slice16(last, s.len16()));
    Ok(Value::string(out))
}

pub fn install(interp: &mut Interp) {
    let proto = interp.protos.string.clone();
    let ctor = super::constructor(
        interp,
        "String",
        1,
        |i, this, a| {
            let s = match a.first() {
                None => JsStr::empty(),
                Some(Value::Symbol(sym)) if i.new_target.is_undefined() => JsStr::from_string(super::symbol::describe(sym)),
                Some(v) => i.to_string(v)?,
            };
            if let Value::Object(o) = this
                && !i.new_target.is_undefined()
            {
                o.borrow_mut().kind = Kind::Boxed(Value::String(s));
                return Ok(this.clone());
            }
            Ok(Value::String(s))
        },
        &proto,
    );
    method(interp, &ctor, "fromCharCode", 1, |i, _, a| {
        let mut units = Vec::with_capacity(a.len());
        for v in a {
            units.push(i.to_uint32(v)? as u16);
        }
        Ok(Value::String(JsStr::from_units(&units)))
    });
    method(interp, &ctor, "fromCodePoint", 1, |i, _, a| {
        let mut out = String::new();
        for v in a {
            let n = i.to_number(v)?;
            if crate::number::fract(n) != 0.0 || !(0.0..=1_114_111.0).contains(&n) {
                let what = i.display(v);
                return i.throw("RangeError", alloc::format!("Invalid code point {what}"));
            }
            out.push(char::from_u32(n as u32).unwrap_or('\u{FFFD}'));
        }
        Ok(Value::string(out))
    });
    method(interp, &ctor, "raw", 1, |i, _, a| {
        let strings = arg(a, 0);
        let raw = i.get(&strings, "raw")?;
        let len = i.length_of(&raw)?;
        let mut out = String::new();
        for k in 0..len {
            let piece = i.get_key(&raw, &PropKey::Index(k as u32))?;
            out.push_str(&i.to_string(&piece)?);
            if k + 1 < len
                && let Some(sub) = a.get(k + 1)
            {
                out.push_str(&i.to_string(sub)?);
            }
        }
        Ok(Value::string(out))
    });

    method(interp, &proto, "toString", 0, |i, this, _| match this {
        Value::String(s) => Ok(Value::String(s.clone())),
        Value::Object(o) => match &o.borrow().kind {
            Kind::Boxed(Value::String(s)) => Ok(Value::String(s.clone())),
            _ => i.type_error("String.prototype.toString requires that 'this' be a String"),
        },
        _ => i.type_error("String.prototype.toString requires that 'this' be a String"),
    });
    method(interp, &proto, "valueOf", 0, |i, this, _| match this {
        Value::String(s) => Ok(Value::String(s.clone())),
        Value::Object(o) => match &o.borrow().kind {
            Kind::Boxed(Value::String(s)) => Ok(Value::String(s.clone())),
            _ => i.type_error("String.prototype.valueOf requires that 'this' be a String"),
        },
        _ => i.type_error("String.prototype.valueOf requires that 'this' be a String"),
    });
    method(interp, &proto, "charAt", 1, |i, this, a| {
        let s = this_string(i, this, "charAt")?;
        let n = i.to_integer(&arg(a, 0))?;
        if n < 0.0 {
            return Ok(Value::String(JsStr::empty()));
        }
        Ok(Value::String(s.char_at(n as usize).unwrap_or_else(JsStr::empty)))
    });
    method(interp, &proto, "charCodeAt", 1, |i, this, a| {
        let s = this_string(i, this, "charCodeAt")?;
        let n = i.to_integer(&arg(a, 0))?;
        if n < 0.0 {
            return Ok(Value::Number(f64::NAN));
        }
        Ok(Value::Number(s.unit_at(n as usize).map_or(f64::NAN, |u| u as f64)))
    });
    method(interp, &proto, "codePointAt", 1, |i, this, a| {
        let s = this_string(i, this, "codePointAt")?;
        let n = i.to_integer(&arg(a, 0))?;
        if n < 0.0 {
            return Ok(Value::Undefined);
        }
        Ok(s.code_point_at(n as usize).map_or(Value::Undefined, |c| Value::Number(c as f64)))
    });
    method(interp, &proto, "at", 1, |i, this, a| {
        let s = this_string(i, this, "at")?;
        let n = i.to_integer(&arg(a, 0))?;
        let len = s.len16() as f64;
        let k = if n < 0.0 { len + n } else { n };
        if k < 0.0 || k >= len {
            return Ok(Value::Undefined);
        }
        Ok(s.char_at(k as usize).map_or(Value::Undefined, Value::String))
    });
    method(interp, &proto, "indexOf", 1, |i, this, a| {
        let s = this_string(i, this, "indexOf")?;
        let needle = i.to_string(&arg(a, 0))?;
        let from = i.to_integer(&arg(a, 1))?.clamp(0.0, s.len16() as f64) as usize;
        Ok(Value::Number(s.index_of(&needle, from).map_or(-1.0, |p| p as f64)))
    });
    method(interp, &proto, "lastIndexOf", 1, |i, this, a| {
        let s = this_string(i, this, "lastIndexOf")?;
        let needle = i.to_string(&arg(a, 0))?;
        let n = i.to_number(&arg(a, 1))?;
        let from = if n.is_nan() { s.len16() } else { libm::trunc(n).clamp(0.0, s.len16() as f64) as usize };
        Ok(Value::Number(s.last_index_of(&needle, from).map_or(-1.0, |p| p as f64)))
    });
    method(interp, &proto, "includes", 1, |i, this, a| {
        let s = this_string(i, this, "includes")?;
        if is_regexp(i, &arg(a, 0))? {
            return i.type_error("First argument to String.prototype.includes must not be a regular expression");
        }
        let needle = i.to_string(&arg(a, 0))?;
        let from = i.to_integer(&arg(a, 1))?.clamp(0.0, s.len16() as f64) as usize;
        Ok(Value::Bool(s.index_of(&needle, from).is_some()))
    });
    method(interp, &proto, "startsWith", 1, |i, this, a| {
        let s = this_string(i, this, "startsWith")?;
        if is_regexp(i, &arg(a, 0))? {
            return i.type_error("First argument to String.prototype.startsWith must not be a regular expression");
        }
        let needle = i.to_string(&arg(a, 0))?;
        let from = i.to_integer(&arg(a, 1))?.clamp(0.0, s.len16() as f64) as usize;
        if s.is_ascii() && needle.is_ascii() {
            return Ok(Value::Bool(s.as_str()[from..].starts_with(needle.as_str())));
        }
        let hay = s.units16();
        let n = needle.units16();
        Ok(Value::Bool(hay.len() >= from + n.len() && hay[from..from + n.len()] == *n))
    });
    method(interp, &proto, "endsWith", 1, |i, this, a| {
        let s = this_string(i, this, "endsWith")?;
        if is_regexp(i, &arg(a, 0))? {
            return i.type_error("First argument to String.prototype.endsWith must not be a regular expression");
        }
        let needle = i.to_string(&arg(a, 0))?;
        let end = match arg(a, 1) {
            Value::Undefined => s.len16(),
            v => i.to_integer(&v)?.clamp(0.0, s.len16() as f64) as usize,
        };
        let hay = s.units16();
        let n = needle.units16();
        Ok(Value::Bool(end >= n.len() && hay[end - n.len()..end] == *n))
    });
    method(interp, &proto, "slice", 2, |i, this, a| {
        let s = this_string(i, this, "slice")?;
        let len = s.len16();
        let start = relative(i, &arg(a, 0), len, 0)?;
        let end = relative(i, &arg(a, 1), len, len)?;
        Ok(Value::String(s.slice16(start, end.max(start))))
    });
    method(interp, &proto, "substring", 2, |i, this, a| {
        let s = this_string(i, this, "substring")?;
        let len = s.len16() as f64;
        let start = i.to_integer(&arg(a, 0))?.clamp(0.0, len) as usize;
        let end = match arg(a, 1) {
            Value::Undefined => len as usize,
            v => i.to_integer(&v)?.clamp(0.0, len) as usize,
        };
        Ok(Value::String(s.slice16(start.min(end), start.max(end))))
    });
    method(interp, &proto, "substr", 2, |i, this, a| {
        let s = this_string(i, this, "substr")?;
        let len = s.len16();
        let start = relative(i, &arg(a, 0), len, 0)?;
        let count = match arg(a, 1) {
            Value::Undefined => len - start,
            v => i.to_integer(&v)?.clamp(0.0, (len - start) as f64) as usize,
        };
        Ok(Value::String(s.slice16(start, start + count)))
    });
    method(interp, &proto, "toUpperCase", 0, |i, this, _| {
        let s = this_string(i, this, "toUpperCase")?;
        Ok(Value::string(if s.is_ascii() { s.to_ascii_uppercase() } else { s.to_uppercase() }))
    });
    method(interp, &proto, "toLowerCase", 0, |i, this, _| {
        let s = this_string(i, this, "toLowerCase")?;
        Ok(Value::string(if s.is_ascii() { s.to_ascii_lowercase() } else { s.to_lowercase() }))
    });
    method(interp, &proto, "toLocaleUpperCase", 0, |i, this, _| {
        let s = this_string(i, this, "toLocaleUpperCase")?;
        Ok(Value::string(s.to_uppercase()))
    });
    method(interp, &proto, "toLocaleLowerCase", 0, |i, this, _| {
        let s = this_string(i, this, "toLocaleLowerCase")?;
        Ok(Value::string(s.to_lowercase()))
    });
    method(interp, &proto, "trim", 0, |i, this, _| {
        let s = this_string(i, this, "trim")?;
        Ok(Value::str(s.trim_matches(is_space)))
    });
    let trim_start = method(interp, &proto, "trimStart", 0, |i, this, _| {
        let s = this_string(i, this, "trimStart")?;
        Ok(Value::str(s.trim_start_matches(is_space)))
    });
    let trim_end = method(interp, &proto, "trimEnd", 0, |i, this, _| {
        let s = this_string(i, this, "trimEnd")?;
        Ok(Value::str(s.trim_end_matches(is_space)))
    });
    proto.define("trimLeft", Value::Object(trim_start), false);
    proto.define("trimRight", Value::Object(trim_end), false);
    method(interp, &proto, "padStart", 2, |i, this, a| pad(i, this, a, true));
    method(interp, &proto, "padEnd", 2, |i, this, a| pad(i, this, a, false));
    method(interp, &proto, "repeat", 1, |i, this, a| {
        let s = this_string(i, this, "repeat")?;
        let n = i.to_integer(&arg(a, 0))?;
        if n < 0.0 || n.is_infinite() {
            return i.throw("RangeError", alloc::format!("Invalid count value: {}", crate::number::to_string(n)));
        }
        if s.len8() as f64 * n > 512.0 * 1024.0 * 1024.0 {
            return i.throw("RangeError", "Invalid string length");
        }
        Ok(Value::string(s.repeat(n as usize)))
    });
    method(interp, &proto, "concat", 1, |i, this, a| {
        let mut s = this_string(i, this, "concat")?;
        for v in a {
            let t = i.to_string(v)?;
            s = JsStr::concat(&s, &t);
        }
        Ok(Value::String(s))
    });
    method(interp, &proto, "split", 2, |i, this, a| {
        if this.is_nullish() {
            return i.type_error("String.prototype.split called on null or undefined");
        }
        let separator = arg(a, 0);
        if !separator.is_nullish() {
            let splitter = i.get_key(&separator, &PropKey::Sym(i.sym.split.clone()))?;
            if !splitter.is_nullish() {
                return i.call(&splitter, separator, vec![this.clone(), arg(a, 1)]);
            }
        }
        let s = i.to_string(this)?;
        let limit = match arg(a, 1) {
            Value::Undefined => u32::MAX as usize,
            v => i.to_uint32(&v)? as usize,
        };
        if limit == 0 {
            return Ok(i.array(Vec::new()));
        }
        if separator.is_undefined() {
            return Ok(i.array(vec![Value::String(s)]));
        }
        let sep = i.to_string(&separator)?;
        let parts: Vec<Value> = if sep.is_empty() {
            if s.is_ascii() {
                s.bytes().take(limit).map(|b| Value::String(JsStr::from_char(b as char))).collect()
            } else {
                s.units().iter().take(limit).map(|&u| Value::String(JsStr::from_units(&[u]))).collect()
            }
        } else if s.is_ascii() && sep.is_ascii() {
            s.split(sep.as_str()).take(limit).map(Value::str).collect()
        } else {
            s.split(sep.as_str()).take(limit).map(Value::str).collect()
        };
        Ok(i.array(parts))
    });
    method(interp, &proto, "replace", 2, |i, this, a| {
        if this.is_nullish() {
            return i.type_error("String.prototype.replace called on null or undefined");
        }
        let pattern = arg(a, 0);
        if !pattern.is_nullish() {
            let replacer = i.get_key(&pattern, &PropKey::Sym(i.sym.replace.clone()))?;
            if !replacer.is_nullish() {
                return i.call(&replacer, pattern, vec![this.clone(), arg(a, 1)]);
            }
        }
        let s = i.to_string(this)?;
        let p = i.to_string(&pattern)?;
        replace_string(i, &s, &p, &arg(a, 1), false)
    });
    method(interp, &proto, "replaceAll", 2, |i, this, a| {
        if this.is_nullish() {
            return i.type_error("String.prototype.replaceAll called on null or undefined");
        }
        let pattern = arg(a, 0);
        if !pattern.is_nullish() {
            if is_regexp(i, &pattern)? {
                let flags = i.get(&pattern, "flags")?;
                let flags = i.to_string(&flags)?;
                if !flags.contains('g') {
                    return i.type_error("replaceAll must be called with a global RegExp");
                }
            }
            let replacer = i.get_key(&pattern, &PropKey::Sym(i.sym.replace.clone()))?;
            if !replacer.is_nullish() {
                return i.call(&replacer, pattern, vec![this.clone(), arg(a, 1)]);
            }
        }
        let s = i.to_string(this)?;
        let p = i.to_string(&pattern)?;
        replace_string(i, &s, &p, &arg(a, 1), true)
    });
    method(interp, &proto, "match", 1, |i, this, a| {
        if this.is_nullish() {
            return i.type_error("String.prototype.match called on null or undefined");
        }
        let pattern = arg(a, 0);
        if !pattern.is_nullish() {
            let matcher = i.get_key(&pattern, &PropKey::Sym(i.sym.match_.clone()))?;
            if !matcher.is_nullish() {
                return i.call(&matcher, pattern, vec![this.clone()]);
            }
        }
        let s = i.to_string(this)?;
        let re = super::regexp::regexp_create(i, &pattern, &Value::Undefined)?;
        i.invoke(&re, "@@match", vec![Value::String(s)])
    });
    method(interp, &proto, "matchAll", 1, |i, this, a| {
        if this.is_nullish() {
            return i.type_error("String.prototype.matchAll called on null or undefined");
        }
        let pattern = arg(a, 0);
        if !pattern.is_nullish() {
            if is_regexp(i, &pattern)? {
                let flags = i.get(&pattern, "flags")?;
                let flags = i.to_string(&flags)?;
                if !flags.contains('g') {
                    return i.type_error("String.prototype.matchAll called with a non-global RegExp argument");
                }
            }
            let matcher = i.get_key(&pattern, &PropKey::Sym(i.sym.match_all.clone()))?;
            if !matcher.is_nullish() {
                return i.call(&matcher, pattern, vec![this.clone()]);
            }
        }
        let s = i.to_string(this)?;
        let re = super::regexp::regexp_create(i, &pattern, &Value::str("g"))?;
        i.invoke(&re, "@@matchAll", vec![Value::String(s)])
    });
    method(interp, &proto, "search", 1, |i, this, a| {
        if this.is_nullish() {
            return i.type_error("String.prototype.search called on null or undefined");
        }
        let pattern = arg(a, 0);
        if !pattern.is_nullish() {
            let searcher = i.get_key(&pattern, &PropKey::Sym(i.sym.search.clone()))?;
            if !searcher.is_nullish() {
                return i.call(&searcher, pattern, vec![this.clone()]);
            }
        }
        let s = i.to_string(this)?;
        let re = super::regexp::regexp_create(i, &pattern, &Value::Undefined)?;
        i.invoke(&re, "@@search", vec![Value::String(s)])
    });
    method(interp, &proto, "localeCompare", 1, |i, this, a| {
        let s = this_string(i, this, "localeCompare")?;
        let other = i.to_string(&arg(a, 0))?;
        Ok(Value::Number(super::intl::collate(&s, &other) as f64))
    });
    method(interp, &proto, "normalize", 0, |i, this, a| {
        let s = this_string(i, this, "normalize")?;
        let form = match arg(a, 0) {
            Value::Undefined => JsStr::new("NFC"),
            v => i.to_string(&v)?,
        };
        if !matches!(form.as_str(), "NFC" | "NFD" | "NFKC" | "NFKD") {
            return i.throw("RangeError", alloc::format!("The normalization form should be one of NFC, NFD, NFKC, NFKD."));
        }
        // Text is kept as written (no composition tables here).
        Ok(Value::String(s))
    });
    method(interp, &proto, "isWellFormed", 0, |i, this, _| {
        this_string(i, this, "isWellFormed")?;
        Ok(Value::Bool(true))
    });
    method(interp, &proto, "toWellFormed", 0, |i, this, _| Ok(Value::String(this_string(i, this, "toWellFormed")?)));
    let iterator = interp.sym.iterator.clone();
    method_sym(interp, &proto, &iterator, "[Symbol.iterator]", 0, |i, this, _| {
        let s = this_string(i, this, "[Symbol.iterator]")?;
        Ok(super::iter::make_iter(i, super::iter::IterKind::String, Value::String(s)))
    });
    // The old HTML methods, which some pages still use.
    for (name, tag, attr) in [("anchor", "a", "name"), ("link", "a", "href"), ("bold", "b", ""), ("italics", "i", ""), ("fontcolor", "font", "color"), ("fontsize", "font", "size"), ("big", "big", ""), ("small", "small", ""), ("strike", "strike", ""), ("sub", "sub", ""), ("sup", "sup", ""), ("fixed", "tt", ""), ("blink", "blink", "")] {
        let f = interp.captured(
            name,
            if attr.is_empty() { 0 } else { 1 },
            |i, d, this, a| {
                let s = i.to_string(this)?;
                let (Value::String(tag), Value::String(attr)) = (&d[0], &d[1]) else { return Ok(Value::Undefined) };
                if attr.is_empty() {
                    return Ok(Value::string(alloc::format!("<{tag}>{s}</{tag}>")));
                }
                let v = i.to_string(&arg(a, 0))?.replace('"', "&quot;");
                Ok(Value::string(alloc::format!("<{tag} {attr}=\"{v}\">{s}</{tag}>")))
            },
            vec![Value::str(tag), Value::str(attr)],
        );
        proto.define_key(PropKey::from_str(name), f, shape::HIDDEN);
    }
}
