//! Array: the constructor, `Array.isArray` and `Array.of`, and the
//! prototype's methods that don't call back into scripts (those are in
//! `prelude.js`). Each works quickly on real arrays and generically (by
//! `length` and indexes) on anything array-like.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::{arg, method, method_sym, relative};
use crate::interp::{Interp, Thrown, same_value_zero, strict_equals, truthy};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

/// The most elements an array may have.
pub const MAX_LENGTH: usize = 200_000_000;

/// A real array's elements, if `this` is one whose prototype is plain
/// (so reading indexes can't run getters).
fn plain_array(interp: &Interp, this: &Value) -> Option<Obj> {
    let Value::Object(o) = this else { return None };
    let b = o.borrow();
    if !matches!(b.kind, Kind::Array(_)) {
        return None;
    }
    let plain_proto = b.proto.as_ref().is_some_and(|p| p.same(&interp.protos.array));
    plain_proto.then(|| o.clone())
}

fn items_of(o: &Obj) -> Vec<Value> {
    match &o.borrow().kind {
        Kind::Array(items) => items.clone(),
        _ => Vec::new(),
    }
}

/// The key for index `i` (indexes past 2^32 - 2 are ordinary names).
fn index_key(i: usize) -> PropKey {
    if i < u32::MAX as usize { PropKey::Index(i as u32) } else { PropKey::Str(JsStr::from_string(crate::number::to_string(i as f64))) }
}

// Generic (array-like) element access counts as script steps, so a loop
// over a huge `length` is stopped like a script's own loop.
fn get_index(interp: &mut Interp, o: &Value, i: usize) -> Thrown<Value> {
    interp.tick()?;
    interp.get_key(o, &index_key(i))
}

fn set_index(interp: &mut Interp, o: &Value, i: usize, v: Value) -> Thrown<()> {
    interp.tick()?;
    interp.set_key(o, index_key(i), v, true)?;
    Ok(())
}

/// The longest an array-like may be (2^53 - 1).
const MAX_SAFE: usize = 9_007_199_254_740_991;

fn set_length(interp: &mut Interp, o: &Value, n: usize) -> Thrown<()> {
    interp.set_key(o, PropKey::Str(JsStr::new("length")), Value::Number(n as f64), true)?;
    Ok(())
}

fn has_index(interp: &mut Interp, o: &Value, i: usize) -> Thrown<bool> {
    let Value::Object(obj) = o else { return Ok(false) };
    interp.tick()?;
    interp.has_key(obj, &index_key(i))
}

/// All of an array-like's elements (holes read as undefined).
pub fn elements(interp: &mut Interp, this: &Value) -> Thrown<Vec<Value>> {
    elements_of(interp, this, false)
}

/// As `elements`; `read_first`: when there are too many to hold, the
/// first is read before saying so (concat reads as it goes, so its getter
/// may throw first).
fn elements_of(interp: &mut Interp, this: &Value, read_first: bool) -> Thrown<Vec<Value>> {
    if let Some(o) = plain_array(interp, this) {
        return Ok(items_of(&o));
    }
    let o = Value::Object(interp.to_object(this)?);
    let n = interp.length_of(&o)?;
    if n > MAX_LENGTH {
        if read_first {
            get_index(interp, &o, 0)?;
        }
        return interp.throw("RangeError", "Invalid array length");
    }
    let mut out = Vec::with_capacity(n.min(1 << 20));
    for i in 0..n {
        out.push(get_index(interp, &o, i)?);
    }
    Ok(out)
}

/// ArraySpeciesCreate: an array (or the subclass's kind) of `length`.
pub fn species_create(interp: &mut Interp, original: &Value, length: &Value) -> Thrown<Value> {
    let n = interp.to_number(length)?;
    let is_array = matches!(original, Value::Object(o) if matches!(o.borrow().kind, Kind::Array(_)) || crate::builtins::proxy::is_array_proxy(o));
    if !is_array {
        return new_array_of_length(interp, n);
    }
    let mut c = interp.get(original, "constructor")?;
    if let Value::Object(co) = &c
        && co.same(&interp.array_ctor())
    {
        return new_array_of_length(interp, n);
    }
    if c.is_object() {
        c = interp.get_key(&c, &PropKey::Sym(interp.sym.species.clone()))?;
        if c.is_null() {
            c = Value::Undefined;
        }
    }
    if c.is_undefined() {
        return new_array_of_length(interp, n);
    }
    if !interp.is_constructor(&c) {
        return interp.type_error("object.constructor[Symbol.species] is not a constructor");
    }
    interp.construct(&c, vec![Value::Number(n)])
}

fn new_array_of_length(interp: &mut Interp, n: f64) -> Thrown<Value> {
    if n < 0.0 || crate::number::fract(n) != 0.0 || n > MAX_LENGTH as f64 {
        return interp.throw("RangeError", "Invalid array length");
    }
    let a = interp.array_obj(vec![Value::Undefined; n as usize]);
    interp.gc_track(&a);
    Ok(Value::Object(a))
}

impl Value {
    pub fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }
}

impl Interp {
    pub(crate) fn array_ctor(&self) -> Obj {
        match self.protos.array.borrow().props.find_str("constructor") {
            Some((slot, _)) => match self.protos.array.borrow().props.value(slot) {
                Value::Object(o) => o.clone(),
                _ => self.protos.array.clone(),
            },
            None => self.protos.array.clone(),
        }
    }
}

/// Sorts by string value, undefined last (the default sort).
pub fn sort_default(interp: &mut Interp, this: &Value) -> Thrown<()> {
    if let Value::Object(o) = this
        && matches!(o.borrow().kind, Kind::Typed(_))
    {
        return super::typed::sort_numeric(interp, this);
    }
    let mut items = elements(interp, this)?;
    let undefined = items.iter().filter(|v| v.is_undefined()).count();
    items.retain(|v| !v.is_undefined());
    let mut keyed: Vec<(JsStr, Value)> = Vec::with_capacity(items.len());
    for v in items {
        let s = interp.to_string(&v)?;
        keyed.push((s, v));
    }
    // Numbers that are all small whole ones compare quickly as text too.
    keyed.sort_by(|a, b| a.0.cmp16(&b.0));
    let mut sorted: Vec<Value> = keyed.into_iter().map(|(_, v)| v).collect();
    sorted.extend(core::iter::repeat_n(Value::Undefined, undefined));
    write_back(interp, this, sorted)
}

/// Replaces an array-like's elements with these.
fn write_back(interp: &mut Interp, this: &Value, values: Vec<Value>) -> Thrown<()> {
    if let Some(o) = plain_array(interp, this) {
        if o.borrow().flags & FROZEN != 0 {
            return interp.type_error("Cannot assign to read only property '0' of object '[object Array]'");
        }
        if let Kind::Array(items) = &mut o.borrow_mut().kind {
            let n = items.len().min(values.len());
            items[..n].clone_from_slice(&values[..n]);
        }
        return Ok(());
    }
    for (i, v) in values.into_iter().enumerate() {
        set_index(interp, this, i, v)?;
    }
    Ok(())
}

fn join(interp: &mut Interp, this: &Value, separator: &str, seen: &mut Vec<Obj>) -> Thrown<JsStr> {
    let items = elements(interp, this)?;
    let mut out = String::new();
    for (i, v) in items.iter().enumerate() {
        if i > 0 {
            out.push_str(separator);
        }
        match v {
            Value::Undefined | Value::Null => {}
            Value::String(s) => out.push_str(s),
            Value::Object(o) if matches!(o.borrow().kind, Kind::Array(_)) => {
                // Arrays inside arrays (and cycles, which give "").
                if seen.iter().any(|s| s.same(o)) {
                    continue;
                }
                seen.push(o.clone());
                let inner = join(interp, v, ",", seen)?;
                seen.pop();
                out.push_str(&inner);
            }
            other => out.push_str(&interp.to_string(other)?),
        }
    }
    Ok(JsStr::from_string(out))
}

fn flatten(interp: &mut Interp, values: Vec<Value>, depth: f64, out: &mut Vec<Value>) -> Thrown<()> {
    for v in values {
        let is_array = depth >= 1.0 && matches!(&v, Value::Object(o) if matches!(o.borrow().kind, Kind::Array(_)));
        if is_array {
            let inner = elements(interp, &v)?;
            flatten(interp, inner, depth - 1.0, out)?;
        } else {
            out.push(v);
        }
    }
    Ok(())
}

pub fn install(interp: &mut Interp) {
    let proto = interp.protos.array.clone();
    let ctor = super::constructor(
        interp,
        "Array",
        1,
        |i, this, a| {
            let items = match a {
                [Value::Number(n)] => {
                    let n = *n;
                    if n < 0.0 || crate::number::fract(n) != 0.0 || n > MAX_LENGTH as f64 {
                        return i.throw("RangeError", "Invalid array length");
                    }
                    vec![Value::Undefined; n as usize]
                }
                other => other.to_vec(),
            };
            // `new Array` and subclasses: `this` becomes the array.
            if let Value::Object(o) = this
                && !i.new_target.is_undefined()
            {
                o.borrow_mut().kind = Kind::Array(items);
                return Ok(this.clone());
            }
            Ok(i.array(items))
        },
        &proto,
    );
    method(interp, &ctor, "isArray", 1, |_, _, a| {
        Ok(Value::Bool(match arg(a, 0) {
            Value::Object(o) => matches!(o.borrow().kind, Kind::Array(_)) || crate::builtins::proxy::is_array_proxy(&o),
            _ => false,
        }))
    });
    method(interp, &ctor, "of", 0, |i, this, a| {
        if i.is_constructor(this) && !matches!(this, Value::Object(o) if o.same(&i.array_ctor())) {
            let out = i.construct(this, vec![Value::Number(a.len() as f64)])?;
            for (k, v) in a.iter().enumerate() {
                if let Value::Object(o) = &out {
                    i.create_data_property(o, PropKey::Index(k as u32), v.clone())?;
                }
            }
            set_length(i, &out, a.len())?;
            return Ok(out);
        }
        Ok(i.array(a.to_vec()))
    });
    let species = interp.native("get [Symbol.species]", 0, |_, this, _| Ok(this.clone()));
    interp.define_accessor_key(&ctor, PropKey::Sym(interp.sym.species.clone()), Some(Value::Object(species)), None, false);

    method(interp, &proto, "push", 1, |i, this, a| {
        if let Some(o) = plain_array(i, this) {
            let mut b = o.borrow_mut();
            if b.flags & (FROZEN | SEALED) != 0 || b.flags & EXTENSIBLE == 0 {
                drop(b);
                return i.type_error("Cannot add property, object is not extensible");
            }
            if let Kind::Array(items) = &mut b.kind {
                if items.len() + a.len() > MAX_LENGTH {
                    drop(b);
                    return i.throw("RangeError", "Invalid array length");
                }
                items.extend_from_slice(a);
                return Ok(Value::Number(items.len() as f64));
            }
        }
        let o = Value::Object(i.to_object(this)?);
        let n = i.length_of(&o)?;
        if n + a.len() > MAX_SAFE {
            return i.type_error("Pushing elements past 2^53-1 length");
        }
        for (k, v) in a.iter().enumerate() {
            set_index(i, &o, n + k, v.clone())?;
        }
        set_length(i, &o, n + a.len())?;
        Ok(Value::Number((n + a.len()) as f64))
    });
    method(interp, &proto, "pop", 0, |i, this, _| {
        if let Some(o) = plain_array(i, this) {
            let mut b = o.borrow_mut();
            if b.flags & FROZEN == 0
                && let Kind::Array(items) = &mut b.kind
            {
                return Ok(items.pop().unwrap_or(Value::Undefined));
            }
        }
        let o = Value::Object(i.to_object(this)?);
        let n = i.length_of(&o)?;
        if n == 0 {
            set_length(i, &o, 0)?;
            return Ok(Value::Undefined);
        }
        let v = get_index(i, &o, n - 1)?;
        if let Value::Object(obj) = &o {
            i.delete_key(obj, &PropKey::Index((n - 1) as u32))?;
        }
        set_length(i, &o, n - 1)?;
        Ok(v)
    });
    method(interp, &proto, "shift", 0, |i, this, _| {
        if let Some(o) = plain_array(i, this) {
            let mut b = o.borrow_mut();
            if b.flags & FROZEN == 0
                && let Kind::Array(items) = &mut b.kind
            {
                return Ok(if items.is_empty() { Value::Undefined } else { items.remove(0) });
            }
        }
        let o = Value::Object(i.to_object(this)?);
        let n = i.length_of(&o)?;
        if n == 0 {
            set_length(i, &o, 0)?;
            return Ok(Value::Undefined);
        }
        let first = get_index(i, &o, 0)?;
        for k in 1..n {
            if has_index(i, &o, k)? {
                let v = get_index(i, &o, k)?;
                set_index(i, &o, k - 1, v)?;
            } else if let Value::Object(obj) = &o {
                i.delete_key(obj, &PropKey::Index((k - 1) as u32))?;
            }
        }
        if let Value::Object(obj) = &o {
            i.delete_key(obj, &PropKey::Index((n - 1) as u32))?;
        }
        set_length(i, &o, n - 1)?;
        Ok(first)
    });
    method(interp, &proto, "unshift", 1, |i, this, a| {
        if let Some(o) = plain_array(i, this) {
            let mut b = o.borrow_mut();
            if b.flags & (FROZEN | SEALED) == 0
                && let Kind::Array(items) = &mut b.kind
            {
                items.splice(0..0, a.iter().cloned());
                return Ok(Value::Number(items.len() as f64));
            }
        }
        let o = Value::Object(i.to_object(this)?);
        let n = i.length_of(&o)?;
        if !a.is_empty() && n + a.len() > MAX_SAFE {
            return i.type_error("Unshift past 2^53-1 length");
        }
        for k in (0..n).rev() {
            if has_index(i, &o, k)? {
                let v = get_index(i, &o, k)?;
                set_index(i, &o, k + a.len(), v)?;
            } else if let Value::Object(obj) = &o {
                i.delete_key(obj, &PropKey::Index((k + a.len()) as u32))?;
            }
        }
        for (k, v) in a.iter().enumerate() {
            set_index(i, &o, k, v.clone())?;
        }
        set_length(i, &o, n + a.len())?;
        Ok(Value::Number((n + a.len()) as f64))
    });
    method(interp, &proto, "slice", 2, |i, this, a| {
        let items = elements(i, this)?;
        let start = relative(i, &arg(a, 0), items.len(), 0)?;
        let end = relative(i, &arg(a, 1), items.len(), items.len())?;
        let part = items.get(start..end.max(start)).map(<[Value]>::to_vec).unwrap_or_default();
        if plain_array(i, this).is_none() && matches!(this, Value::Object(o) if matches!(o.borrow().kind, Kind::Array(_))) {
            let out = species_create(i, this, &Value::Number(part.len() as f64))?;
            for (k, v) in part.into_iter().enumerate() {
                if let Value::Object(o) = &out {
                    i.create_data_property(o, PropKey::Index(k as u32), v)?;
                }
            }
            return Ok(out);
        }
        Ok(i.array(part))
    });
    method(interp, &proto, "splice", 2, |i, this, a| {
        if let Some(o) = plain_array(i, this) {
            let len = match &o.borrow().kind {
                Kind::Array(items) => items.len(),
                _ => 0,
            };
            let start = relative(i, &arg(a, 0), len, 0)?;
            let count = match a.len() {
                0 => 0,
                1 => len - start,
                _ => (i.to_integer(&a[1])?.max(0.0) as usize).min(len - start),
            };
            if o.borrow().flags & FROZEN != 0 {
                return i.type_error("Cannot add/remove sealed array elements");
            }
            let removed: Vec<Value> = match &mut o.borrow_mut().kind {
                Kind::Array(items) => items.splice(start..start + count, a.iter().skip(2).cloned()).collect(),
                _ => Vec::new(),
            };
            return Ok(i.array(removed));
        }
        let o = Value::Object(i.to_object(this)?);
        let len = i.length_of(&o)?;
        let start = relative(i, &arg(a, 0), len, 0)?;
        let count = match a.len() {
            0 => 0,
            1 => len - start,
            _ => (i.to_integer(&a[1])?.max(0.0) as usize).min(len - start),
        };
        let mut items = elements(i, &o)?;
        let removed: Vec<Value> = items.splice(start..start + count, a.iter().skip(2).cloned()).collect();
        for (k, v) in items.iter().enumerate() {
            set_index(i, &o, k, v.clone())?;
        }
        for k in items.len()..len {
            if let Value::Object(obj) = &o {
                i.delete_key(obj, &PropKey::Index(k as u32))?;
            }
        }
        set_length(i, &o, items.len())?;
        Ok(i.array(removed))
    });
    method(interp, &proto, "concat", 1, |i, this, a| {
        let mut out = Vec::new();
        let first = Value::Object(i.to_object(this)?);
        for v in core::iter::once(&first).chain(a.iter()) {
            let spreadable = match v {
                Value::Object(o) => {
                    let s = i.get_key(v, &PropKey::Sym(i.sym.is_concat_spreadable.clone()))?;
                    if s.is_undefined() { matches!(o.borrow().kind, Kind::Array(_)) || crate::builtins::proxy::is_array_proxy(o) } else { truthy(&s) }
                }
                _ => false,
            };
            if spreadable {
                out.extend(elements_of(i, v, true)?);
            } else {
                out.push(v.clone());
            }
            if out.len() > MAX_LENGTH {
                return i.throw("RangeError", "Invalid array length");
            }
        }
        Ok(i.array(out))
    });
    method(interp, &proto, "join", 1, |i, this, a| {
        let separator = match arg(a, 0) {
            Value::Undefined => JsStr::new(","),
            v => i.to_string(&v)?,
        };
        let mut seen = Vec::new();
        if let Value::Object(o) = this {
            seen.push(o.clone());
        }
        Ok(Value::String(join(i, this, &separator, &mut seen)?))
    });
    method(interp, &proto, "toString", 0, |i, this, _| {
        let join_fn = i.get(this, "join")?;
        if join_fn.is_callable() {
            return i.call(&join_fn, this.clone(), Vec::new());
        }
        Ok(Value::string(super::object::to_string_tag(i, this)?))
    });
    method(interp, &proto, "toLocaleString", 0, |i, this, _| {
        let items = elements(i, this)?;
        let mut parts = Vec::new();
        for v in items {
            if v.is_nullish() {
                parts.push(String::new());
            } else {
                let s = i.invoke(&v, "toLocaleString", Vec::new())?;
                parts.push(String::from(i.to_string(&s)?.as_str()));
            }
        }
        Ok(Value::string(parts.join(",")))
    });
    method(interp, &proto, "reverse", 0, |i, this, _| {
        if let Some(o) = plain_array(i, this) {
            if o.borrow().flags & FROZEN != 0 {
                return i.type_error("Cannot assign to read only property '0' of object '[object Array]'");
            }
            if let Kind::Array(items) = &mut o.borrow_mut().kind {
                items.reverse();
            }
            return Ok(this.clone());
        }
        let mut items = elements(i, this)?;
        items.reverse();
        write_back(i, this, items)?;
        Ok(this.clone())
    });
    method(interp, &proto, "indexOf", 1, |i, this, a| {
        let target = arg(a, 0);
        if let Some(o) = plain_array(i, this) {
            let b = o.borrow();
            if let Kind::Array(items) = &b.kind {
                let len = items.len();
                drop(b);
                let from = relative(i, &arg(a, 1), len, 0)?;
                let b = o.borrow();
                if let Kind::Array(items) = &b.kind {
                    let found = items.iter().skip(from).position(|v| strict_equals(v, &target)).map(|p| p + from);
                    return Ok(Value::Number(found.map_or(-1.0, |p| p as f64)));
                }
            }
        }
        let o = Value::Object(i.to_object(this)?);
        let len = i.length_of(&o)?;
        let from = relative(i, &arg(a, 1), len, 0)?;
        for k in from..len {
            if has_index(i, &o, k)? && strict_equals(&get_index(i, &o, k)?, &target) {
                return Ok(Value::Number(k as f64));
            }
        }
        Ok(Value::Number(-1.0))
    });
    method(interp, &proto, "lastIndexOf", 1, |i, this, a| {
        let items = elements(i, this)?;
        if items.is_empty() {
            return Ok(Value::Number(-1.0));
        }
        let from = if a.len() > 1 {
            let n = i.to_integer(&a[1])?;
            if n < 0.0 { items.len() as f64 + n } else { n.min(items.len() as f64 - 1.0) }
        } else {
            items.len() as f64 - 1.0
        };
        if from < 0.0 {
            return Ok(Value::Number(-1.0));
        }
        let target = arg(a, 0);
        let found = (0..=from as usize).rev().find(|&k| strict_equals(&items[k], &target));
        Ok(Value::Number(found.map_or(-1.0, |p| p as f64)))
    });
    method(interp, &proto, "includes", 1, |i, this, a| {
        let items = elements(i, this)?;
        let from = relative(i, &arg(a, 1), items.len(), 0)?;
        let target = arg(a, 0);
        Ok(Value::Bool(items.iter().skip(from).any(|v| same_value_zero(v, &target))))
    });
    method(interp, &proto, "at", 1, |i, this, a| {
        let o = Value::Object(i.to_object(this)?);
        let len = i.length_of(&o)? as f64;
        let n = i.to_integer(&arg(a, 0))?;
        let k = if n < 0.0 { len + n } else { n };
        if k < 0.0 || k >= len {
            return Ok(Value::Undefined);
        }
        get_index(i, &o, k as usize)
    });
    method(interp, &proto, "fill", 1, |i, this, a| {
        let o = Value::Object(i.to_object(this)?);
        let len = i.length_of(&o)?;
        let start = relative(i, &arg(a, 1), len, 0)?;
        let end = relative(i, &arg(a, 2), len, len)?;
        let v = arg(a, 0);
        if let Some(arr) = plain_array(i, &o) {
            if arr.borrow().flags & FROZEN != 0 {
                return i.type_error("Cannot assign to read only property '0' of object '[object Array]'");
            }
            if let Kind::Array(items) = &mut arr.borrow_mut().kind {
                for item in items.iter_mut().take(end).skip(start) {
                    *item = v.clone();
                }
            }
            return Ok(o);
        }
        for k in start..end {
            set_index(i, &o, k, v.clone())?;
        }
        Ok(o)
    });
    method(interp, &proto, "copyWithin", 2, |i, this, a| {
        let o = Value::Object(i.to_object(this)?);
        let items = elements(i, &o)?;
        let len = items.len();
        let target = relative(i, &arg(a, 0), len, 0)?;
        let start = relative(i, &arg(a, 1), len, 0)?;
        let end = relative(i, &arg(a, 2), len, len)?;
        let count = end.saturating_sub(start).min(len - target);
        let mut out = items.clone();
        out[target..target + count].clone_from_slice(&items[start..start + count]);
        write_back(i, &o, out)?;
        Ok(o)
    });
    method(interp, &proto, "flat", 0, |i, this, a| {
        let depth = match arg(a, 0) {
            Value::Undefined => 1.0,
            v => i.to_integer(&v)?,
        };
        let items = elements(i, this)?;
        let mut out = Vec::new();
        flatten(i, items, depth, &mut out)?;
        Ok(i.array(out))
    });
    method(interp, &proto, "toReversed", 0, |i, this, _| {
        let mut items = elements(i, this)?;
        items.reverse();
        Ok(i.array(items))
    });
    method(interp, &proto, "toSpliced", 2, |i, this, a| {
        let mut items = elements(i, this)?;
        let len = items.len();
        let start = relative(i, &arg(a, 0), len, 0)?;
        let count = match a.len() {
            0 => 0,
            1 => len - start,
            _ => (i.to_integer(&a[1])?.max(0.0) as usize).min(len - start),
        };
        items.splice(start..start + count, a.iter().skip(2).cloned());
        Ok(i.array(items))
    });
    method(interp, &proto, "with", 2, |i, this, a| {
        let mut items = elements(i, this)?;
        let len = items.len() as f64;
        let n = i.to_integer(&arg(a, 0))?;
        let k = if n < 0.0 { len + n } else { n };
        if k < 0.0 || k >= len {
            return i.throw("RangeError", "Invalid index");
        }
        items[k as usize] = arg(a, 1);
        Ok(i.array(items))
    });
    let values = method(interp, &proto, "values", 0, |i, this, _| {
        let o = i.to_object(this)?;
        Ok(super::iter::make_iter(i, super::iter::IterKind::ArrayValues, Value::Object(o)))
    });
    method(interp, &proto, "keys", 0, |i, this, _| {
        let o = i.to_object(this)?;
        Ok(super::iter::make_iter(i, super::iter::IterKind::ArrayKeys, Value::Object(o)))
    });
    method(interp, &proto, "entries", 0, |i, this, _| {
        let o = i.to_object(this)?;
        Ok(super::iter::make_iter(i, super::iter::IterKind::ArrayEntries, Value::Object(o)))
    });
    proto.define_key(PropKey::Sym(interp.sym.iterator.clone()), Value::Object(values.clone()), shape::HIDDEN);
    interp.intrinsics.array_values = values;
    let unscopables = Obj::new(None, Kind::Plain);
    for name in ["at", "copyWithin", "entries", "fill", "find", "findIndex", "findLast", "findLastIndex", "flat", "flatMap", "includes", "keys", "toReversed", "toSorted", "toSpliced", "values"] {
        unscopables.define(name, Value::Bool(true), true);
    }
    proto.define_key(PropKey::Sym(interp.sym.unscopables.clone()), Value::Object(unscopables), shape::CONFIGURABLE);
    let _ = method_sym;
}

// Native loops for the self-hosted array methods (prelude.js). Their
// callbacks are called from here, which nests the program's stack once per
// loop (not per element); deep down, they decline (return undefined) and
// the self-hosted loop does the work without nesting. Each does what the
// self-hosted loop does, step for step.

/// Whether a native loop may call back into scripts here.
fn may_nest(interp: &Interp) -> bool {
    interp.native_depth < crate::interp::MAX_NATIVE_DEPTH / 2
}

/// `k in O ? O[k] : (absent)`.
fn present(interp: &mut Interp, o: &Obj, k: usize) -> Thrown<Option<Value>> {
    {
        let b = o.borrow();
        if let Kind::Array(items) = &b.kind
            && k < items.len()
        {
            return Ok(Some(items[k].clone()));
        }
    }
    let key = index_key(k);
    if interp.has_key(o, &key)? { Ok(Some(interp.get_key(&Value::Object(o.clone()), &key)?)) } else { Ok(None) }
}

/// `O[k]`.
fn element(interp: &mut Interp, o: &Obj, k: usize) -> Thrown<Value> {
    {
        let b = o.borrow();
        if let Kind::Array(items) = &b.kind
            && k < items.len()
        {
            return Ok(items[k].clone());
        }
    }
    interp.get_key(&Value::Object(o.clone()), &index_key(k))
}

/// `A[k] = v` (in strict code).
fn put(interp: &mut Interp, a: &Value, k: usize, v: Value) -> Thrown<()> {
    if let Value::Object(o) = a {
        let mut b = o.borrow_mut();
        let frozen = b.flags & FROZEN != 0;
        let appendable = b.flags & EXTENSIBLE != 0 && b.props.is_empty();
        if let Kind::Array(items) = &mut b.kind
            && !frozen
        {
            if k < items.len() {
                let old = core::mem::replace(&mut items[k], v);
                drop(b);
                drop(old);
                return Ok(());
            }
            if k == items.len() && appendable {
                items.push(v);
                return Ok(());
            }
        }
    }
    interp.set_key(a, index_key(k), v, true)?;
    Ok(())
}

fn length_arg(a: &[Value], i: usize) -> usize {
    match a.get(i) {
        Some(Value::Number(n)) if *n > 0.0 => *n as usize,
        _ => 0,
    }
}

/// The loops prelude.js uses, on its helper object.
pub fn prelude_loops(interp: &Interp, helpers: &Obj) {
    // forEachLoop(O, len, callback, thisArg): true.
    method(interp, helpers, "forEachLoop", 4, |i, _, a| {
        let (Value::Object(o), cb, this_arg) = (arg(a, 0), arg(a, 2), arg(a, 3)) else { return Ok(Value::Undefined) };
        if !may_nest(i) {
            return Ok(Value::Undefined);
        }
        let ov = Value::Object(o.clone());
        for k in 0..length_arg(a, 1) {
            i.tick()?;
            if let Some(v) = present(i, &o, k)? {
                i.call_function(&cb, this_arg.clone(), &[v, Value::Number(k as f64), ov.clone()])?;
            }
        }
        Ok(Value::Bool(true))
    });
    // mapLoop(O, len, callback, thisArg, A): A.
    method(interp, helpers, "mapLoop", 5, |i, _, a| {
        let (Value::Object(o), cb, this_arg, out) = (arg(a, 0), arg(a, 2), arg(a, 3), arg(a, 4)) else { return Ok(Value::Undefined) };
        if !may_nest(i) {
            return Ok(Value::Undefined);
        }
        let ov = Value::Object(o.clone());
        for k in 0..length_arg(a, 1) {
            i.tick()?;
            if let Some(v) = present(i, &o, k)? {
                let r = i.call_function(&cb, this_arg.clone(), &[v, Value::Number(k as f64), ov.clone()])?;
                put(i, &out, k, r)?;
            }
        }
        Ok(out)
    });
    // filterLoop(O, len, callback, thisArg, A): A.
    method(interp, helpers, "filterLoop", 5, |i, _, a| {
        let (Value::Object(o), cb, this_arg, out) = (arg(a, 0), arg(a, 2), arg(a, 3), arg(a, 4)) else { return Ok(Value::Undefined) };
        if !may_nest(i) {
            return Ok(Value::Undefined);
        }
        let ov = Value::Object(o.clone());
        let mut to = 0;
        for k in 0..length_arg(a, 1) {
            i.tick()?;
            if let Some(v) = present(i, &o, k)? {
                let r = i.call_function(&cb, this_arg.clone(), &[v.clone(), Value::Number(k as f64), ov.clone()])?;
                if truthy(&r) {
                    put(i, &out, to, v)?;
                    to += 1;
                }
            }
        }
        Ok(out)
    });
    // someLoop(O, len, callback, thisArg, every): whether one passed (or,
    // for every, whether one failed).
    method(interp, helpers, "someLoop", 5, |i, _, a| {
        let (Value::Object(o), cb, this_arg, every) = (arg(a, 0), arg(a, 2), arg(a, 3), truthy(&arg(a, 4))) else { return Ok(Value::Undefined) };
        if !may_nest(i) {
            return Ok(Value::Undefined);
        }
        let ov = Value::Object(o.clone());
        for k in 0..length_arg(a, 1) {
            i.tick()?;
            if let Some(v) = present(i, &o, k)? {
                let r = i.call_function(&cb, this_arg.clone(), &[v, Value::Number(k as f64), ov.clone()])?;
                if truthy(&r) != every {
                    return Ok(Value::Bool(true));
                }
            }
        }
        Ok(Value::Bool(false))
    });
    // findIndexLoop(O, len, predicate, thisArg): the index, or -1.
    method(interp, helpers, "findIndexLoop", 4, |i, _, a| {
        let (Value::Object(o), cb, this_arg) = (arg(a, 0), arg(a, 2), arg(a, 3)) else { return Ok(Value::Undefined) };
        if !may_nest(i) {
            return Ok(Value::Undefined);
        }
        let ov = Value::Object(o.clone());
        for k in 0..length_arg(a, 1) {
            i.tick()?;
            let v = element(i, &o, k)?;
            let r = i.call_function(&cb, this_arg.clone(), &[v, Value::Number(k as f64), ov.clone()])?;
            if truthy(&r) {
                return Ok(Value::Number(k as f64));
            }
        }
        Ok(Value::Number(-1.0))
    });
    // reduceLoop(O, len, callback, k, acc): [acc].
    method(interp, helpers, "reduceLoop", 5, |i, _, a| {
        let (Value::Object(o), cb, mut acc) = (arg(a, 0), arg(a, 2), arg(a, 4)) else { return Ok(Value::Undefined) };
        if !may_nest(i) {
            return Ok(Value::Undefined);
        }
        let ov = Value::Object(o.clone());
        for k in length_arg(a, 3)..length_arg(a, 1) {
            i.tick()?;
            if let Some(v) = present(i, &o, k)? {
                acc = i.call_function(&cb, Value::Undefined, &[acc, v, Value::Number(k as f64), ov.clone()])?;
            }
        }
        Ok(i.array(vec![acc]))
    });
    // mergeSort(values, compare): values, sorted (a stable merge sort that
    // asks the same questions in the same order as the one in prelude.js).
    method(interp, helpers, "mergeSort", 2, |i, _, a| {
        let (Value::Object(o), compare) = (arg(a, 0), arg(a, 1)) else { return Ok(Value::Undefined) };
        if !may_nest(i) {
            return Ok(Value::Undefined);
        }
        let mut items = match &o.borrow().kind {
            Kind::Array(items) => items.clone(),
            _ => return Ok(Value::Undefined),
        };
        let n = items.len();
        let mut other = vec![Value::Undefined; n];
        let mut width = 1;
        while width < n {
            let mut lo = 0;
            while lo < n {
                let mid = (lo + width).min(n);
                let hi = (lo + 2 * width).min(n);
                let (mut x, mut y, mut k) = (lo, mid, lo);
                while x < mid && y < hi {
                    let c = i.call_function(&compare, Value::Undefined, &[items[y].clone(), items[x].clone()])?;
                    let below = match c {
                        Value::Number(c) => c < 0.0,
                        c => i.compare(&c, &Value::Number(0.0), crate::bytecode::Cmp::Lt)?,
                    };
                    if below {
                        other[k] = items[y].clone();
                        y += 1;
                    } else {
                        other[k] = items[x].clone();
                        x += 1;
                    }
                    k += 1;
                }
                while x < mid {
                    other[k] = items[x].clone();
                    x += 1;
                    k += 1;
                }
                while y < hi {
                    other[k] = items[y].clone();
                    y += 1;
                    k += 1;
                }
                lo += 2 * width;
            }
            core::mem::swap(&mut items, &mut other);
            width *= 2;
        }
        if let Kind::Array(list) = &mut o.borrow_mut().kind {
            *list = items;
        }
        Ok(Value::Object(o))
    });
}
