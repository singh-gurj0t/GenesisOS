//! How a console shows a value: strings quoted inside arrays and objects,
//! objects and arrays spelled out (a few levels deep), functions, classes,
//! errors, maps, sets, dates, promises and the host's objects by kind.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::interp::{Interp, type_of};
use crate::number;
use crate::value::*;

/// The deepest nesting shown in full.
const MAX_DEPTH: usize = 2;

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'").replace('\n', "\\n"))
}

pub fn inspect(interp: &mut Interp, value: &Value, depth: usize) -> String {
    match value {
        Value::Undefined => String::from("undefined"),
        Value::Null => String::from("null"),
        Value::Bool(b) => String::from(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if *n == 0.0 && n.is_sign_negative() {
                String::from("-0")
            } else {
                number::to_string(*n)
            }
        }
        Value::BigInt(b) => format!("{}n", b.to_string_radix(10)),
        Value::Symbol(s) => super::symbol::describe(s),
        Value::String(s) if depth == 0 => String::from(s.as_str()),
        Value::String(s) => quote(s),
        Value::Object(o) => inspect_object(interp, o, value, depth),
    }
}

enum Look {
    Array(Vec<Value>),
    #[allow(dead_code)]
    Function { class: bool, name: Option<String> },
    Error,
    Map(Vec<(Value, Value)>),
    Set(Vec<Value>),
    Date(f64),
    Boxed(Value),
    Promise(Option<(bool, Value)>),
    RegExp(String),
    Plain,
    Host,
    Typed(String, Vec<Value>),
    Other(&'static str),
}

fn inspect_object(interp: &mut Interp, o: &Obj, value: &Value, depth: usize) -> String {
    let look = {
        let b = o.borrow();
        match &b.kind {
            Kind::Array(items) => Look::Array(items.iter().take(101).cloned().collect()),
            Kind::Function(Func::Script(c)) => Look::Function { class: c.code.is(crate::bytecode::CLASS_CONSTRUCTOR), name: None },
            Kind::Function(_) => Look::Function { class: false, name: None },
            Kind::Proxy(Some(p)) if p.callable => Look::Function { class: false, name: None },
            Kind::Error => Look::Error,
            Kind::Map(m) => Look::Map(m.entries.iter().flatten().take(100).cloned().collect()),
            Kind::Set(m) => Look::Set(m.entries.iter().flatten().take(100).map(|(k, _)| k.clone()).collect()),
            Kind::Date(ms) => Look::Date(*ms),
            Kind::Boxed(inner) => Look::Boxed(inner.clone()),
            Kind::RegExp(regex) => Look::RegExp(format!("/{}/{}", regex.source, regex.flags.text())),
            Kind::Promise(PromiseState::Pending(_)) => Look::Promise(None),
            Kind::Promise(PromiseState::Fulfilled(v)) => Look::Promise(Some((false, v.clone()))),
            Kind::Promise(PromiseState::Rejected(v)) => Look::Promise(Some((true, v.clone()))),
            Kind::Host(_) => Look::Host,
            Kind::Typed(t) => Look::Typed(String::from(t.kind.name()), (0..t.len().min(100)).map(|i| t.get(i)).collect()),
            Kind::ArrayBuffer(b) => Look::Other(if b.borrow().is_empty() { "ArrayBuffer { byteLength: 0 }" } else { "ArrayBuffer" }),
            Kind::WeakMap(_) => Look::Other("WeakMap { <items unknown> }"),
            Kind::WeakSet(_) => Look::Other("WeakSet { <items unknown> }"),
            Kind::WeakRef(_) => Look::Other("WeakRef"),
            Kind::Generator(_) => Look::Other("Object [Generator] {}"),
            Kind::Proxy(_) => Look::Plain,
            _ => Look::Plain,
        }
    };
    let nested = |interp: &mut Interp, v: &Value| inspect(interp, v, depth + 1);
    match look {
        Look::Function { class, .. } => {
            let name = match interp.get(value, "name") {
                Ok(Value::String(s)) if !s.is_empty() => Some(s.to_string()),
                _ => None,
            };
            match (class, name) {
                (true, Some(n)) => format!("[class {n}]"),
                (true, None) => String::from("[class (anonymous)]"),
                (false, Some(n)) => format!("[Function: {n}]"),
                (false, None) => String::from("[Function (anonymous)]"),
            }
        }
        Look::Error => interp.describe(value),
        Look::Host => match interp.describe_host {
            Some(describe) => describe(interp, value),
            None => String::from("[object]"),
        },
        Look::Date(ms) => super::date::iso(ms).unwrap_or_else(|| String::from("Invalid Date")),
        Look::Promise(None) => String::from("Promise { <pending> }"),
        Look::Promise(Some((rejected, v))) => format!("Promise {{ {}{} }}", if rejected { "<rejected> " } else { "" }, nested(interp, &v)),
        Look::Boxed(inner) => format!("[{}: {}]", capitalize(type_of(&inner)), inspect(interp, &inner, depth + 1)),
        Look::RegExp(text) => text,
        Look::Other(text) => String::from(text),
        _ if depth > MAX_DEPTH => String::from(if matches!(look, Look::Array(_)) { "[Array]" } else { "[Object]" }),
        Look::Array(values) => {
            let total = match &o.borrow().kind {
                Kind::Array(items) => items.len(),
                _ => values.len(),
            };
            let parts: Vec<String> = values.iter().take(100).map(|v| nested(interp, v)).collect();
            let more = if total > 100 { format!(", ... {} more items", total - 100) } else { String::new() };
            if parts.is_empty() { String::from("[]") } else { format!("[ {}{more} ]", parts.join(", ")) }
        }
        Look::Typed(name, values) => {
            let parts: Vec<String> = values.iter().map(|v| nested(interp, v)).collect();
            format!("{name}({}) [{}]", values.len(), if parts.is_empty() { String::new() } else { format!(" {} ", parts.join(", ")) })
        }
        Look::Map(entries) => {
            let parts: Vec<String> = entries.iter().map(|(k, v)| format!("{} => {}", nested(interp, k), nested(interp, v))).collect();
            format!("Map({}) {{{}}}", entries.len(), if parts.is_empty() { String::new() } else { format!(" {} ", parts.join(", ")) })
        }
        Look::Set(values) => {
            let parts: Vec<String> = values.iter().map(|v| nested(interp, v)).collect();
            format!("Set({}) {{{}}}", values.len(), if parts.is_empty() { String::new() } else { format!(" {} ", parts.join(", ")) })
        }
        Look::Plain => {
            let keys = interp.keys(value, false);
            let mut parts = Vec::new();
            for key in keys.iter().take(50) {
                let shown_key = if !key.is_empty() && key.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') && !key.starts_with(|c: char| c.is_ascii_digit()) {
                    key.to_string()
                } else if key.chars().all(|c| c.is_ascii_digit()) && !key.is_empty() {
                    key.to_string()
                } else {
                    quote(key)
                };
                let item = interp.get(value, key).unwrap_or(Value::Undefined);
                parts.push(format!("{shown_key}: {}", nested(interp, &item)));
            }
            // A class's instances show its name.
            let prefix = class_name(interp, o).map(|n| format!("{n} ")).unwrap_or_default();
            if parts.is_empty() { format!("{prefix}{{}}") } else { format!("{prefix}{{ {} }}", parts.join(", ")) }
        }
    }
}

/// The name of the class an object was made by, unless it's a plain
/// object.
fn class_name(interp: &mut Interp, o: &Obj) -> Option<String> {
    let proto = o.borrow().proto.clone()?;
    if proto.same(&interp.protos.object) {
        return None;
    }
    let ctor = proto.borrow().own("constructor")?;
    let Slot::Data { value: ctor, .. } = ctor else { return None };
    match interp.get(&ctor, "name") {
        Ok(Value::String(s)) if !s.is_empty() && s.as_str() != "Object" => Some(s.to_string()),
        _ => None,
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}
