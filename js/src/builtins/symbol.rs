//! Symbol: unique keys, the well-known symbols, and the registry
//! (`Symbol.for`).

use alloc::format;
use alloc::string::String;

use super::{arg, constant, method, method_sym};
use crate::interp::{Interp, Symbols, Thrown};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

const WELL_KNOWN: [(&str, u32); 13] = [
    ("iterator", 1),
    ("asyncIterator", 2),
    ("hasInstance", 3),
    ("toPrimitive", 4),
    ("toStringTag", 5),
    ("species", 6),
    ("isConcatSpreadable", 7),
    ("unscopables", 8),
    ("match", 9),
    ("matchAll", 10),
    ("replace", 11),
    ("search", 12),
    ("split", 13),
];

/// A well-known symbol by name ("iterator" is `Symbol.iterator`).
pub fn well_known(name: &str) -> Option<Sym> {
    WELL_KNOWN.iter().find(|(n, _)| *n == name).map(|&(n, id)| Sym::with_id(id, &format!("Symbol.{n}")))
}

pub fn symbols() -> Symbols {
    let s = |n: &str| well_known(n).unwrap();
    Symbols {
        iterator: s("iterator"),
        async_iterator: s("asyncIterator"),
        has_instance: s("hasInstance"),
        to_primitive: s("toPrimitive"),
        to_string_tag: s("toStringTag"),
        species: s("species"),
        is_concat_spreadable: s("isConcatSpreadable"),
        unscopables: s("unscopables"),
        match_: s("match"),
        match_all: s("matchAll"),
        replace: s("replace"),
        search: s("search"),
        split: s("split"),
    }
}

fn this_symbol(interp: &Interp, this: &Value) -> Thrown<Sym> {
    match this {
        Value::Symbol(s) => Ok(s.clone()),
        Value::Object(o) => match &o.borrow().kind {
            Kind::Boxed(Value::Symbol(s)) => Ok(s.clone()),
            _ => interp.type_error("Symbol.prototype method called on incompatible receiver"),
        },
        _ => interp.type_error("Symbol.prototype method called on incompatible receiver"),
    }
}

pub fn describe(s: &Sym) -> String {
    format!("Symbol({})", s.description().map(|d| d.as_str()).unwrap_or(""))
}

pub fn install(interp: &mut Interp) {
    let proto = interp.protos.symbol.clone();
    let ctor = super::constructor(
        interp,
        "Symbol",
        0,
        |i, _, a| {
            if !i.new_target.is_undefined() {
                return i.type_error("Symbol is not a constructor");
            }
            let description = match arg(a, 0) {
                Value::Undefined => None,
                v => Some(i.to_string(&v)?),
            };
            Ok(Value::Symbol(Sym::new(description)))
        },
        &proto,
    );
    for (name, _) in WELL_KNOWN {
        constant(&ctor, name, Value::Symbol(well_known(name).unwrap()));
    }
    method(interp, &ctor, "for", 1, |i, _, a| {
        let key = i.to_string(&arg(a, 0))?;
        if let Some(s) = i.registry.iter().find(|s| s.description() == Some(&key)) {
            return Ok(Value::Symbol(s.clone()));
        }
        let s = Sym::registered(key);
        i.registry.push(s.clone());
        Ok(Value::Symbol(s))
    });
    method(interp, &ctor, "keyFor", 1, |i, _, a| match arg(a, 0) {
        Value::Symbol(s) if s.0.registered => Ok(s.description().cloned().map_or(Value::Undefined, Value::String)),
        Value::Symbol(_) => Ok(Value::Undefined),
        other => {
            let what = i.display(&other);
            i.type_error(format!("{what} is not a symbol"))
        }
    });
    method(interp, &proto, "toString", 0, |i, this, _| {
        let s = this_symbol(i, this)?;
        Ok(Value::string(describe(&s)))
    });
    method(interp, &proto, "valueOf", 0, |i, this, _| Ok(Value::Symbol(this_symbol(i, this)?)));
    super::getter(interp, &proto, "description", |i, this, _| {
        let s = this_symbol(i, this)?;
        Ok(s.description().cloned().map_or(Value::Undefined, Value::String))
    });
    let to_primitive = interp.sym.to_primitive.clone();
    let f = method_sym(interp, &proto, &to_primitive, "[Symbol.toPrimitive]", 1, |i, this, _| Ok(Value::Symbol(this_symbol(i, this)?)));
    proto.define_key(PropKey::Sym(to_primitive), Value::Object(f), shape::CONFIGURABLE);
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("Symbol"), shape::CONFIGURABLE);
    let _ = JsStr::empty();
}
