//! RegExp: the constructor, `exec` and `test`, the flags and `source`,
//! and the methods strings hand regular expressions to (`Symbol.match`,
//! `Symbol.replace`, `Symbol.search`, `Symbol.split`, `Symbol.matchAll`).
//! The matching itself is in [`crate::regex`].

use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::{arg, getter, method, method_sym};
use crate::interp::{Interp, Thrown, truthy};
use crate::regex::{Match, Regex, Text};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

/// The last string searched, as characters (searching the same long
/// string again and again, as `exec` loops do, needn't convert it each
/// time).
pub struct TextCache {
    pub text: Option<(JsStr, Rc<Text>)>,
}

fn text_for(interp: &mut Interp, s: &JsStr) -> Rc<Text> {
    if let Some((cached, text)) = &interp.regex_cache.text
        && cached.ptr_eq(s)
    {
        return text.clone();
    }
    let text = Rc::new(Text::new(s));
    interp.regex_cache.text = Some((s.clone(), text.clone()));
    text
}

pub fn as_regexp(value: &Value) -> Option<(Obj, Rc<Regex>)> {
    let Value::Object(o) = value else { return None };
    match &o.borrow().kind {
        Kind::RegExp(r) => Some((o.clone(), r.clone())),
        _ => None,
    }
}

fn this_regexp(interp: &Interp, this: &Value, name: &str) -> Thrown<(Obj, Rc<Regex>)> {
    as_regexp(this).ok_or(()).or_else(|_| interp.type_error(format!("RegExp.prototype.{name} requires that 'this' be a RegExp object")))
}

/// `new RegExp(pattern, flags)`.
pub fn regexp_create(interp: &mut Interp, pattern: &Value, flags: &Value) -> Thrown<Value> {
    let (source, default_flags) = match as_regexp(pattern) {
        Some((_, r)) => (JsStr::new(&r.source), JsStr::from_string(r.flags.text())),
        None => match pattern {
            Value::Undefined => (JsStr::new("(?:)"), JsStr::empty()),
            other => (interp.to_string(other)?, JsStr::empty()),
        },
    };
    let flags = match flags {
        Value::Undefined => default_flags,
        other => interp.to_string(other)?,
    };
    let source_text = if source.is_empty() { JsStr::new("(?:)") } else { source };
    let regex = match Regex::new(&source_text, &flags) {
        Ok(r) => r,
        Err(e) => {
            let e = e.strip_prefix("Invalid regular expression: ").map(String::from).unwrap_or(e);
            return interp.throw("SyntaxError", format!("Invalid regular expression: /{source_text}/{flags}: {e}"));
        }
    };
    Ok(Value::Object(interp.make_regexp(Rc::new(regex))))
}

fn last_index(interp: &mut Interp, o: &Obj) -> Thrown<usize> {
    let found = {
        let b = o.borrow();
        b.props.find_str("lastIndex").map(|(slot, _)| b.props.value(slot).clone())
    };
    match found {
        Some(Value::Number(n)) if n >= 0.0 => Ok(n as usize),
        Some(v) => interp.to_length(&v),
        None => Ok(0),
    }
}

fn set_last_index(interp: &mut Interp, o: &Obj, n: usize) -> Thrown<()> {
    let key = PropKey::Str(JsStr::new("lastIndex"));
    let ok = {
        let mut b = o.borrow_mut();
        match b.props.find(&key) {
            Some((slot, flags)) if flags & shape::WRITABLE != 0 && b.flags & FROZEN == 0 => {
                *b.props.value_mut(slot) = Value::Number(n as f64);
                true
            }
            _ => false,
        }
    };
    if !ok {
        interp.set_key(&Value::Object(o.clone()), key, Value::Number(n as f64), true)?;
    }
    Ok(())
}

/// The built-in exec: the next match (minding lastIndex for global and
/// sticky ones), with the text it searched.
fn builtin_exec(interp: &mut Interp, o: &Obj, regex: &Regex, s: &JsStr) -> Thrown<Option<(Match, Rc<Text>)>> {
    let uses_last = regex.flags.global || regex.flags.sticky;
    let start = if uses_last { last_index(interp, o)? } else { 0 };
    if start > s.len16() {
        if uses_last {
            set_last_index(interp, o, 0)?;
        }
        return Ok(None);
    }
    let text = text_for(interp, s);
    let from = text.char_at(start);
    let found = match regex.find_at(&text.chars, from) {
        Ok(m) => m,
        Err(e) => return interp.throw("RangeError", e),
    };
    match found {
        Some(m) => {
            if uses_last {
                set_last_index(interp, o, text.unit(m.end))?;
            }
            Ok(Some((m, text)))
        }
        None => {
            if uses_last {
                set_last_index(interp, o, 0)?;
            }
            Ok(None)
        }
    }
}

fn group_value(text: &Text, g: Option<(usize, usize)>) -> Value {
    match g {
        Some((s, e)) => Value::string(text.slice(s, e)),
        None => Value::Undefined,
    }
}

/// The array exec gives back: the match, its groups, `index`, `input`,
/// `groups` (and `indices`, with the d flag).
fn exec_result(interp: &mut Interp, regex: &Regex, s: &JsStr, m: &Match, text: &Text) -> Value {
    let mut items = vec![Value::string(text.slice(m.start, m.end))];
    items.extend(m.groups.iter().map(|g| group_value(text, *g)));
    let result = interp.array_obj(items);
    let groups = if regex.names.is_empty() {
        Value::Undefined
    } else {
        let g = Obj::new(None, Kind::Plain);
        for (name, number) in &regex.names {
            g.define_key(PropKey::from_str(name), group_value(text, m.groups.get(number - 1).copied().flatten()), shape::DEFAULT);
        }
        Value::Object(g)
    };
    {
        let mut b = result.borrow_mut();
        b.define_own(PropKey::Str(JsStr::new("index")), Value::Number(text.unit(m.start) as f64), shape::DEFAULT);
        b.define_own(PropKey::Str(JsStr::new("input")), Value::String(s.clone()), shape::DEFAULT);
        b.define_own(PropKey::Str(JsStr::new("groups")), groups, shape::DEFAULT);
    }
    if regex.flags.indices {
        let pair = |i: &Interp, g: Option<(usize, usize)>| match g {
            Some((a, b)) => i.array(vec![Value::Number(text.unit(a) as f64), Value::Number(text.unit(b) as f64)]),
            None => Value::Undefined,
        };
        let mut list = vec![pair(interp, Some((m.start, m.end)))];
        list.extend(m.groups.iter().map(|g| pair(interp, *g)));
        let indices = interp.array_obj(list);
        let named = if regex.names.is_empty() {
            Value::Undefined
        } else {
            let g = Obj::new(None, Kind::Plain);
            for (name, number) in &regex.names {
                g.define_key(PropKey::from_str(name), pair(interp, m.groups.get(number - 1).copied().flatten()), shape::DEFAULT);
            }
            Value::Object(g)
        };
        indices.define_key(PropKey::Str(JsStr::new("groups")), named, shape::DEFAULT);
        result.define_key(PropKey::Str(JsStr::new("indices")), Value::Object(indices), shape::DEFAULT);
    }
    Value::Object(result)
}

/// Whether `r` uses the built-in exec (so the quick paths apply).
fn builtin(interp: &Interp, r: &Value) -> Option<(Obj, Rc<Regex>)> {
    let (o, regex) = as_regexp(r)?;
    if o.borrow().props.find_str("exec").is_some() {
        return None;
    }
    let p = interp.protos.regexp.borrow();
    let is_builtin = p.props.find_str("exec").is_some_and(|(slot, _)| matches!(p.props.value(slot), Value::Object(f) if matches!(f.borrow().kind, Kind::Function(Func::Native(_)))));
    let plain_proto = o.borrow().proto.as_ref().is_some_and(|q| q.same(&interp.protos.regexp));
    (is_builtin && plain_proto).then_some((o, regex))
}

/// RegExpExec: `r.exec(s)` (the script's own exec, if it has one).
fn regexp_exec(interp: &mut Interp, r: &Value, s: &JsStr) -> Thrown<Value> {
    if let Some((o, regex)) = builtin(interp, r) {
        return Ok(match builtin_exec(interp, &o, &regex, s)? {
            Some((m, text)) => exec_result(interp, &regex, s, &m, &text),
            None => Value::Null,
        });
    }
    let exec = interp.get(r, "exec")?;
    if exec.is_callable() {
        let result = interp.call(&exec, r.clone(), vec![Value::String(s.clone())])?;
        if !result.is_object() && !result.is_null() {
            return interp.type_error("exec result must be an object or null");
        }
        return Ok(result);
    }
    let (o, regex) = this_regexp(interp, r, "exec")?;
    Ok(match builtin_exec(interp, &o, &regex, s)? {
        Some((m, text)) => exec_result(interp, &regex, s, &m, &text),
        None => Value::Null,
    })
}

fn flags_of(interp: &mut Interp, r: &Value) -> Thrown<String> {
    let f = interp.get(r, "flags")?;
    Ok(String::from(interp.to_string(&f)?.as_str()))
}

fn replace(interp: &mut Interp, r: &Value, s: &JsStr, replacement: &Value) -> Thrown<Value> {
    let functional = replacement.is_callable();
    let template = if functional { JsStr::empty() } else { interp.to_string(replacement)? };
    // The matches, quickly with the built-in exec.
    struct Found {
        matched: String,
        position: usize,
        captures: Vec<Value>,
        groups: Value,
    }
    let mut found: Vec<Found> = Vec::new();
    if let Some((o, regex)) = builtin(interp, r) {
        let global = regex.flags.global;
        if global {
            set_last_index(interp, &o, 0)?;
        }
        loop {
            let Some((m, text)) = builtin_exec(interp, &o, &regex, s)? else { break };
            let groups = if regex.names.is_empty() {
                Value::Undefined
            } else {
                let g = Obj::new(None, Kind::Plain);
                for (name, number) in &regex.names {
                    g.define_key(PropKey::from_str(name), group_value(&text, m.groups.get(number - 1).copied().flatten()), shape::DEFAULT);
                }
                Value::Object(g)
            };
            if m.start == m.end && global {
                // An empty match: step past it.
                let next = text.unit(m.end) + 1;
                set_last_index(interp, &o, next)?;
            }
            found.push(Found { matched: text.slice(m.start, m.end), position: text.unit(m.start), captures: m.groups.iter().map(|g| group_value(&text, *g)).collect(), groups });
            if !global {
                break;
            }
        }
    } else {
        let flags = flags_of(interp, r)?;
        let global = flags.contains('g');
        if global {
            interp.set_key(r, PropKey::Str(JsStr::new("lastIndex")), Value::Number(0.0), true)?;
        }
        loop {
            let result = regexp_exec(interp, r, s)?;
            if result.is_null() {
                break;
            }
            let matched = interp.get_key(&result, &PropKey::Index(0))?;
            let matched = String::from(interp.to_string(&matched)?.as_str());
            if matched.is_empty() && global {
                let li = interp.get(r, "lastIndex")?;
                let li = interp.to_length(&li)?;
                interp.set_key(r, PropKey::Str(JsStr::new("lastIndex")), Value::Number((li + 1) as f64), true)?;
            }
            let n = interp.length_of(&result)?;
            let mut captures = Vec::new();
            for k in 1..n {
                let c = interp.get_key(&result, &PropKey::Index(k as u32))?;
                captures.push(if c.is_undefined() { c } else { Value::String(interp.to_string(&c)?) });
            }
            let position = interp.get(&result, "index")?;
            let position = interp.to_integer(&position)?.clamp(0.0, s.len16() as f64) as usize;
            let groups = interp.get(&result, "groups")?;
            found.push(Found { matched, position, captures, groups });
            if !global {
                break;
            }
        }
    }
    let mut out = String::new();
    let mut next = 0;
    for f in found {
        let piece = if functional {
            let mut args = vec![Value::string(f.matched.clone())];
            args.extend(f.captures.iter().cloned());
            args.push(Value::Number(f.position as f64));
            args.push(Value::String(s.clone()));
            if !f.groups.is_undefined() {
                args.push(f.groups.clone());
            }
            let r = interp.call(replacement, Value::Undefined, args)?;
            String::from(interp.to_string(&r)?.as_str())
        } else {
            let groups = if f.groups.is_undefined() { Value::Undefined } else { Value::Object(interp.to_object(&f.groups)?) };
            super::string::expand(&template, &f.matched, f.position, s, &f.captures, &groups, interp)?
        };
        if f.position >= next {
            out.push_str(&s.slice16(next, f.position));
            out.push_str(&piece);
            next = f.position + crate::string::length16(&f.matched);
        }
    }
    out.push_str(&s.slice16(next, s.len16()));
    Ok(Value::string(out))
}

fn split(interp: &mut Interp, r: &Value, s: &JsStr, limit: &Value) -> Thrown<Value> {
    let limit = match limit {
        Value::Undefined => u32::MAX as usize,
        v => interp.to_uint32(v)? as usize,
    };
    let (_, regex) = match as_regexp(r) {
        Some(found) => found,
        None => {
            let source = interp.get(r, "source")?;
            let made = regexp_create(interp, &source, &Value::Undefined)?;
            as_regexp(&made).unwrap()
        }
    };
    let mut out: Vec<Value> = Vec::new();
    if limit == 0 {
        return Ok(interp.array(out));
    }
    let text = text_for(interp, s);
    let size = text.chars.len();
    let find = |interp: &Interp, at: usize| -> Thrown<Option<Match>> {
        // Matches from `at`, ignoring the regex's own lastIndex and y.
        let mut copy_flags = regex.flags;
        copy_flags.sticky = false;
        let _ = copy_flags;
        regex.find_at(&text.chars, at).or_else(|e| interp.throw("RangeError", e))
    };
    if size == 0 {
        if find(interp, 0)?.is_none_or(|m| m.end != 0 || m.start != 0) {
            out.push(Value::String(s.clone()));
        }
        return Ok(interp.array(out));
    }
    let mut p = 0;
    let mut q = 0;
    while q < size {
        let Some(m) = find(interp, q)? else { break };
        if m.start >= size {
            break;
        }
        if m.end == p || (m.end == m.start && m.start == p) {
            q = m.start + 1;
            continue;
        }
        out.push(Value::string(text.slice(p, m.start)));
        if out.len() == limit {
            return Ok(interp.array(out));
        }
        for g in &m.groups {
            out.push(group_value(&text, *g));
            if out.len() == limit {
                return Ok(interp.array(out));
            }
        }
        p = m.end;
        q = if m.end == m.start { m.end + 1 } else { m.end };
    }
    out.push(Value::string(text.slice(p, size)));
    Ok(interp.array(out))
}

pub fn install(interp: &mut Interp) {
    let proto = interp.protos.regexp.clone();
    let ctor = super::constructor(
        interp,
        "RegExp",
        2,
        |i, _, a| {
            let pattern = arg(a, 0);
            // RegExp(re) without new gives re itself.
            if i.new_target.is_undefined()
                && arg(a, 1).is_undefined()
                && let Some((o, _)) = as_regexp(&pattern)
            {
                return Ok(Value::Object(o));
            }
            let made = regexp_create(i, &pattern, &arg(a, 1))?;
            // A subclass's instance has its prototype.
            if let Value::Object(nt) = i.new_target.clone()
                && let Value::Object(m) = &made
            {
                let p = i.get(&Value::Object(nt), "prototype")?;
                if let Value::Object(p) = p
                    && !p.same(&i.protos.regexp)
                {
                    i.set_prototype_of(m, Some(p))?;
                }
            }
            Ok(made)
        },
        &proto,
    );
    let species = interp.native("get [Symbol.species]", 0, |_, this, _| Ok(this.clone()));
    interp.define_accessor_key(&ctor, PropKey::Sym(interp.sym.species.clone()), Some(Value::Object(species)), None, false);
    method(interp, &proto, "exec", 1, |i, this, a| {
        let (o, regex) = this_regexp(i, this, "exec")?;
        let s = i.to_string(&arg(a, 0))?;
        Ok(match builtin_exec(i, &o, &regex, &s)? {
            Some((m, text)) => exec_result(i, &regex, &s, &m, &text),
            None => Value::Null,
        })
    });
    method(interp, &proto, "test", 1, |i, this, a| {
        let s = i.to_string(&arg(a, 0))?;
        if let Some((o, regex)) = builtin(i, this) {
            return Ok(Value::Bool(builtin_exec(i, &o, &regex, &s)?.is_some()));
        }
        let result = regexp_exec(i, this, &s)?;
        Ok(Value::Bool(!result.is_null()))
    });
    method(interp, &proto, "toString", 0, |i, this, _| {
        if !this.is_object() {
            return i.type_error("RegExp.prototype.toString requires that 'this' be an Object");
        }
        let source = i.get(this, "source")?;
        let source = i.to_string(&source)?;
        let flags = flags_of(i, this)?;
        Ok(Value::string(format!("/{source}/{flags}")))
    });
    method(interp, &proto, "compile", 2, |i, this, a| {
        let (o, _) = this_regexp(i, this, "compile")?;
        let made = regexp_create(i, &arg(a, 0), &arg(a, 1))?;
        if let Some((_, r)) = as_regexp(&made) {
            o.borrow_mut().kind = Kind::RegExp(r);
        }
        set_last_index(i, &o, 0)?;
        Ok(this.clone())
    });
    getter(interp, &proto, "source", |i, this, _| match as_regexp(this) {
        Some((_, r)) => Ok(Value::string(escape_source(&r.source))),
        None if matches!(this, Value::Object(o) if o.same(&i.protos.regexp)) => Ok(Value::str("(?:)")),
        None => i.type_error("RegExp.prototype.source getter called on non-RegExp"),
    });
    getter(interp, &proto, "flags", |i, this, _| {
        if !this.is_object() {
            return i.type_error("RegExp.prototype.flags getter called on non-object");
        }
        let mut out = String::new();
        for (flag, name) in [('d', "hasIndices"), ('g', "global"), ('i', "ignoreCase"), ('m', "multiline"), ('s', "dotAll"), ('u', "unicode"), ('v', "unicodeSets"), ('y', "sticky")] {
            if truthy(&i.get(this, name)?) {
                out.push(flag);
            }
        }
        Ok(Value::string(out))
    });
    macro_rules! flag {
        ($name:expr, $field:ident) => {
            getter(interp, &proto, $name, |i, this, _| match as_regexp(this) {
                Some((_, r)) => Ok(Value::Bool(r.flags.$field)),
                None if matches!(this, Value::Object(o) if o.same(&i.protos.regexp)) => Ok(Value::Undefined),
                None => i.type_error(concat!("RegExp.prototype.", $name, " getter called on non-RegExp")),
            });
        };
    }
    flag!("global", global);
    flag!("ignoreCase", ignore_case);
    flag!("multiline", multiline);
    flag!("dotAll", dot_all);
    flag!("unicode", unicode);
    flag!("sticky", sticky);
    flag!("hasIndices", indices);
    getter(interp, &proto, "unicodeSets", |_, _, _| Ok(Value::Bool(false)));

    let sym = interp.sym.match_.clone();
    method_sym(interp, &proto, &sym, "[Symbol.match]", 1, |i, this, a| {
        let s = i.to_string(&arg(a, 0))?;
        let flags = flags_of(i, this)?;
        if !flags.contains('g') {
            return regexp_exec(i, this, &s);
        }
        let mut found = Vec::new();
        if let Some((o, regex)) = builtin(i, this) {
            set_last_index(i, &o, 0)?;
            while let Some((m, text)) = builtin_exec(i, &o, &regex, &s)? {
                if m.start == m.end {
                    set_last_index(i, &o, text.unit(m.end) + 1)?;
                }
                found.push(Value::string(text.slice(m.start, m.end)));
            }
        } else {
            i.set_key(this, PropKey::Str(JsStr::new("lastIndex")), Value::Number(0.0), true)?;
            loop {
                let result = regexp_exec(i, this, &s)?;
                if result.is_null() {
                    break;
                }
                let matched = i.get_key(&result, &PropKey::Index(0))?;
                let matched = i.to_string(&matched)?;
                if matched.is_empty() {
                    let li = i.get(this, "lastIndex")?;
                    let li = i.to_length(&li)?;
                    i.set_key(this, PropKey::Str(JsStr::new("lastIndex")), Value::Number((li + 1) as f64), true)?;
                }
                found.push(Value::String(matched));
            }
        }
        Ok(if found.is_empty() { Value::Null } else { i.array(found) })
    });
    let sym = interp.sym.replace.clone();
    method_sym(interp, &proto, &sym, "[Symbol.replace]", 2, |i, this, a| {
        let s = i.to_string(&arg(a, 0))?;
        replace(i, this, &s, &arg(a, 1))
    });
    let sym = interp.sym.search.clone();
    method_sym(interp, &proto, &sym, "[Symbol.search]", 1, |i, this, a| {
        let s = i.to_string(&arg(a, 0))?;
        let saved = i.get(this, "lastIndex")?;
        i.set_key(this, PropKey::Str(JsStr::new("lastIndex")), Value::Number(0.0), true)?;
        let result = regexp_exec(i, this, &s)?;
        i.set_key(this, PropKey::Str(JsStr::new("lastIndex")), saved, true)?;
        if result.is_null() {
            return Ok(Value::Number(-1.0));
        }
        i.get(&result, "index")
    });
    let sym = interp.sym.split.clone();
    method_sym(interp, &proto, &sym, "[Symbol.split]", 2, |i, this, a| {
        let s = i.to_string(&arg(a, 0))?;
        split(i, this, &s, &arg(a, 1))
    });
    let sym = interp.sym.match_all.clone();
    method_sym(interp, &proto, &sym, "[Symbol.matchAll]", 1, |i, this, a| {
        let s = i.to_string(&arg(a, 0))?;
        let flags = flags_of(i, this)?;
        let source = match as_regexp(this) {
            Some((_, r)) => Value::string(r.source.clone()),
            None => i.get(this, "source")?,
        };
        let clone = regexp_create(i, &source, &Value::string(flags.clone()))?;
        let li = i.get(this, "lastIndex")?;
        let li = i.to_length(&li)?;
        if let Value::Object(o) = &clone {
            set_last_index(i, o, li)?;
        }
        let state = i.array(vec![clone, Value::String(s), Value::Bool(flags.contains('g'))]);
        Ok(super::iter::make_iter(i, super::iter::IterKind::RegExpString, state))
    });
}

/// `source` as it must read inside slashes: "/" escaped, line breaks
/// spelled out.
fn escape_source(source: &str) -> String {
    let mut out = String::new();
    let mut in_class = false;
    let mut escaped = false;
    for c in source.chars() {
        if escaped {
            out.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' => {
                out.push(c);
                escaped = true;
            }
            '[' => {
                in_class = true;
                out.push(c);
            }
            ']' => {
                in_class = false;
                out.push(c);
            }
            '/' if !in_class => out.push_str("\\/"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            _ => out.push(c),
        }
    }
    out
}

/// The next match for a matchAll iterator (state: [regexp, string,
/// global]), or None when done.
pub fn match_all_next(interp: &mut Interp, state: &Value) -> Thrown<Option<Value>> {
    let re = interp.get_key(state, &PropKey::Index(0))?;
    let s = interp.get_key(state, &PropKey::Index(1))?;
    let global = truthy(&interp.get_key(state, &PropKey::Index(2))?);
    let Value::String(s) = s else { return Ok(None) };
    if re.is_undefined() {
        return Ok(None);
    }
    let result = regexp_exec(interp, &re, &s)?;
    if result.is_null() {
        return Ok(None);
    }
    if global {
        let matched = interp.get_key(&result, &PropKey::Index(0))?;
        let matched = interp.to_string(&matched)?;
        if matched.is_empty() {
            let li = interp.get(&re, "lastIndex")?;
            let li = interp.to_length(&li)?;
            interp.set_key(&re, PropKey::Str(JsStr::new("lastIndex")), Value::Number((li + 1) as f64), true)?;
        }
    } else if let Value::Object(st) = state
        && let Kind::Array(items) = &mut st.borrow_mut().kind
    {
        // A non-global one gives a single match.
        items[0] = Value::Undefined;
    }
    Ok(Some(result))
}
