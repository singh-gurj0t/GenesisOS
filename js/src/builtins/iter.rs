//! The built-in iterators (over arrays, strings, maps, sets and regexp
//! matches), %IteratorPrototype%, and the Iterator helpers (`map`,
//! `filter`, `take`... on iterators).

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use super::{arg, method, method_sym};
use crate::interp::{Interp, Thrown, truthy};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum IterKind {
    ArrayValues,
    ArrayKeys,
    ArrayEntries,
    String,
    MapEntries,
    MapKeys,
    MapValues,
    SetValues,
    SetEntries,
    RegExpString,
    /// An iterator helper: `target` holds [source, next, function,
    /// counter or limit], `kind2` says which helper.
    Helper(Helper),
    /// Iterator.from's wrapper of an iterator-like object.
    Wrap,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Helper {
    Map,
    Filter,
    Take,
    Drop,
    FlatMap,
}

pub struct IterData {
    pub kind: IterKind,
    pub target: Value,
    pub at: usize,
    /// For maps and sets: the list's epoch when `at` was counted.
    pub epoch: u32,
    pub done: bool,
    /// For flatMap: the inner iterator being read.
    pub inner: Option<(Value, Value)>,
}

pub fn make_iter(interp: &mut Interp, kind: IterKind, target: Value) -> Value {
    let proto = match kind {
        IterKind::ArrayValues | IterKind::ArrayKeys | IterKind::ArrayEntries => interp.protos.array_iterator.clone(),
        IterKind::String => interp.protos.string_iterator.clone(),
        IterKind::MapEntries | IterKind::MapKeys | IterKind::MapValues => interp.protos.map_iterator.clone(),
        IterKind::SetValues | IterKind::SetEntries => interp.protos.set_iterator.clone(),
        IterKind::RegExpString => interp.protos.regexp_string_iterator.clone(),
        IterKind::Helper(_) | IterKind::Wrap => interp.helper_proto.clone().unwrap_or_else(|| interp.protos.iterator.clone()),
    };
    let epoch = match &target {
        Value::Object(o) => match &o.borrow().kind {
            Kind::Map(m) | Kind::Set(m) => m.epoch,
            _ => 0,
        },
        _ => 0,
    };
    let it = Obj::new(Some(proto), Kind::Iter(Box::new(IterData { kind, target, at: 0, epoch, done: false, inner: None })));
    Value::Object(it)
}

/// Whether `f` is the array iterators' built-in `next`.
pub fn is_builtin_next(f: &Value) -> bool {
    matches!(f, Value::Object(o) if matches!(&o.borrow().kind, Kind::Function(Func::Native(n)) if *n as *const () as usize == array_next as *const () as usize))
}

pub fn is_builtin_string_iterator(f: &Value) -> bool {
    matches!(f, Value::Object(o) if matches!(&o.borrow().kind, Kind::Function(Func::Native(_))))
}

/// The next value of a built-in iterator, or None.
fn step(interp: &mut Interp, it: &Obj) -> Thrown<Option<Value>> {
    let (kind, target, at, epoch, done) = {
        let b = it.borrow();
        let Kind::Iter(d) = &b.kind else { return interp.type_error("next called on incompatible receiver") };
        (d.kind, d.target.clone(), d.at, d.epoch, d.done)
    };
    if done {
        return Ok(None);
    }
    let set_at = |n: usize, done: bool| {
        if let Kind::Iter(d) = &mut it.borrow_mut().kind {
            d.at = n;
            d.done = done;
        }
    };
    match kind {
        IterKind::ArrayValues | IterKind::ArrayKeys | IterKind::ArrayEntries => {
            let len = match &target {
                Value::Object(o) => match &o.borrow().kind {
                    Kind::Array(items) => Some(items.len()),
                    Kind::Typed(t) => Some(t.len()),
                    _ => None,
                },
                _ => None,
            };
            let len = match len {
                Some(n) => n,
                None => interp.length_of(&target)?,
            };
            if at >= len {
                set_at(at, true);
                return Ok(None);
            }
            set_at(at + 1, false);
            Ok(Some(match kind {
                IterKind::ArrayKeys => Value::Number(at as f64),
                IterKind::ArrayValues => interp.get_key(&target, &PropKey::Index(at as u32))?,
                _ => {
                    let v = interp.get_key(&target, &PropKey::Index(at as u32))?;
                    interp.array(vec![Value::Number(at as f64), v])
                }
            }))
        }
        IterKind::String => {
            let Value::String(s) = &target else { return Ok(None) };
            match s.as_str()[at..].chars().next() {
                Some(c) => {
                    set_at(at + c.len_utf8(), false);
                    Ok(Some(Value::String(JsStr::from_char(c))))
                }
                None => {
                    set_at(at, true);
                    Ok(None)
                }
            }
        }
        IterKind::MapEntries | IterKind::MapKeys | IterKind::MapValues | IterKind::SetValues | IterKind::SetEntries => {
            let Value::Object(o) = &target else { return Ok(None) };
            let entry = {
                let b = o.borrow();
                let (Kind::Map(m) | Kind::Set(m)) = &b.kind else { return Ok(None) };
                let mut at = if m.epoch != epoch { at.min(m.entries.len()) } else { at };
                if m.epoch != epoch {
                    // The list was tidied: start from the live entry count
                    // seen so far.
                    at = 0;
                }
                while at < m.entries.len() && m.entries[at].is_none() {
                    at += 1;
                }
                let found = m.entries.get(at).cloned().flatten();
                (found, at, m.epoch)
            };
            let (found, at, new_epoch) = entry;
            if let Kind::Iter(d) = &mut it.borrow_mut().kind {
                d.epoch = new_epoch;
                d.at = at + 1;
                if found.is_none() {
                    d.done = true;
                }
            }
            let Some((k, v)) = found else { return Ok(None) };
            Ok(Some(match kind {
                IterKind::MapKeys | IterKind::SetValues => k,
                IterKind::MapValues => v,
                IterKind::SetEntries => interp.array(vec![k.clone(), k]),
                _ => interp.array(vec![k, v]),
            }))
        }
        IterKind::RegExpString => match super::regexp::match_all_next(interp, &target)? {
            Some(m) => Ok(Some(m)),
            None => {
                set_at(at, true);
                Ok(None)
            }
        },
        IterKind::Wrap => {
            let next = interp.get_key(&target, &PropKey::Index(1))?;
            let source = interp.get_key(&target, &PropKey::Index(0))?;
            match interp.iterator_step(&source, &next)? {
                Some(v) => Ok(Some(v)),
                None => {
                    set_at(at, true);
                    Ok(None)
                }
            }
        }
        IterKind::Helper(h) => helper_step(interp, it, h, &target, at),
    }
}

fn helper_step(interp: &mut Interp, it: &Obj, h: Helper, state: &Value, at: usize) -> Thrown<Option<Value>> {
    let source = interp.get_key(state, &PropKey::Index(0))?;
    let next = interp.get_key(state, &PropKey::Index(1))?;
    let f = interp.get_key(state, &PropKey::Index(2))?;
    let finish = |done: bool, n: usize| {
        if let Kind::Iter(d) = &mut it.borrow_mut().kind {
            d.done = done;
            d.at = n;
        }
    };
    match h {
        Helper::Map => match interp.iterator_step(&source, &next)? {
            Some(v) => {
                finish(false, at + 1);
                Ok(Some(interp.call(&f, Value::Undefined, vec![v, Value::Number(at as f64)])?))
            }
            None => {
                finish(true, at);
                Ok(None)
            }
        },
        Helper::Filter => {
            let mut n = at;
            loop {
                match interp.iterator_step(&source, &next)? {
                    Some(v) => {
                        let keep = interp.call(&f, Value::Undefined, vec![v.clone(), Value::Number(n as f64)])?;
                        n += 1;
                        if truthy(&keep) {
                            finish(false, n);
                            return Ok(Some(v));
                        }
                    }
                    None => {
                        finish(true, n);
                        return Ok(None);
                    }
                }
            }
        }
        Helper::Take => {
            let limit = match f {
                Value::Number(n) => n,
                _ => 0.0,
            };
            if at as f64 >= limit {
                finish(true, at);
                interp.iterator_close(&source)?;
                return Ok(None);
            }
            match interp.iterator_step(&source, &next)? {
                Some(v) => {
                    finish(false, at + 1);
                    Ok(Some(v))
                }
                None => {
                    finish(true, at);
                    Ok(None)
                }
            }
        }
        Helper::Drop => {
            let limit = match f {
                Value::Number(n) => n as usize,
                _ => 0,
            };
            let mut n = at;
            while n < limit {
                if interp.iterator_step(&source, &next)?.is_none() {
                    finish(true, n);
                    return Ok(None);
                }
                n += 1;
            }
            finish(false, n);
            match interp.iterator_step(&source, &next)? {
                Some(v) => Ok(Some(v)),
                None => {
                    finish(true, n);
                    Ok(None)
                }
            }
        }
        Helper::FlatMap => loop {
            let inner = match &it.borrow().kind {
                Kind::Iter(d) => d.inner.clone(),
                _ => None,
            };
            if let Some((ii, inext)) = inner {
                if let Some(v) = interp.iterator_step(&ii, &inext)? {
                    return Ok(Some(v));
                }
                if let Kind::Iter(d) = &mut it.borrow_mut().kind {
                    d.inner = None;
                }
            }
            match interp.iterator_step(&source, &next)? {
                Some(v) => {
                    let mapped = interp.call(&f, Value::Undefined, vec![v, Value::Number(at as f64)])?;
                    let pair = interp.get_iterator(&mapped)?;
                    if let Kind::Iter(d) = &mut it.borrow_mut().kind {
                        d.inner = Some(pair);
                        d.at += 1;
                    }
                }
                None => {
                    finish(true, at);
                    return Ok(None);
                }
            }
        },
    }
}

fn array_next(interp: &mut Interp, this: &Value, _: &[Value]) -> Thrown<Value> {
    let Value::Object(it) = this else { return interp.type_error("next method called on incompatible receiver") };
    match step(interp, it)? {
        Some(v) => Ok(interp.iter_result(v, false)),
        None => Ok(interp.iter_result(Value::Undefined, true)),
    }
}

/// The iterator's source, next method, as for a helper.
fn iterated(interp: &mut Interp, this: &Value) -> Thrown<(Value, Value)> {
    if !this.is_object() {
        return interp.type_error("Iterator helper called on non-object");
    }
    let next = interp.get(this, "next")?;
    Ok((this.clone(), next))
}

fn helper(interp: &mut Interp, this: &Value, h: Helper, f: Value) -> Thrown<Value> {
    let (source, next) = iterated(interp, this)?;
    let state = interp.array(vec![source, next, f]);
    Ok(make_iter(interp, IterKind::Helper(h), state))
}

pub fn install(interp: &mut Interp) {
    let iterator = interp.protos.iterator.clone();
    let sym = interp.sym.iterator.clone();
    method_sym(interp, &iterator, &sym, "[Symbol.iterator]", 0, |_, this, _| Ok(this.clone()));
    let async_iterator = interp.protos.async_iterator.clone();
    let sym = interp.sym.async_iterator.clone();
    method_sym(interp, &async_iterator, &sym, "[Symbol.asyncIterator]", 0, |_, this, _| Ok(this.clone()));

    for (proto, tag) in [
        (interp.protos.array_iterator.clone(), "Array Iterator"),
        (interp.protos.string_iterator.clone(), "String Iterator"),
        (interp.protos.map_iterator.clone(), "Map Iterator"),
        (interp.protos.set_iterator.clone(), "Set Iterator"),
        (interp.protos.regexp_string_iterator.clone(), "RegExp String Iterator"),
    ] {
        method(interp, &proto, "next", 0, array_next);
        proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str(tag), shape::CONFIGURABLE);
    }

    // Iterator, and its helpers.
    let ctor = super::constructor(
        interp,
        "Iterator",
        0,
        |i, this, _| {
            if i.new_target.is_undefined() || matches!(&i.new_target, Value::Object(o) if o.borrow().props.find_str("from").is_some()) {
                return i.type_error("Iterator cannot be constructed directly");
            }
            Ok(this.clone())
        },
        &iterator,
    );
    method(interp, &ctor, "from", 1, |i, _, a| {
        let v = arg(a, 0);
        let method = if v.is_object() || matches!(v, Value::String(_)) { i.get_key(&v, &PropKey::Sym(i.sym.iterator.clone()))? } else { Value::Undefined };
        let (it, next) = if method.is_callable() {
            let it = i.call(&method, v.clone(), Vec::new())?;
            let next = i.get(&it, "next")?;
            (it, next)
        } else {
            let next = i.get(&v, "next")?;
            (v, next)
        };
        // Already one of ours.
        if let Value::Object(o) = &it {
            let mut p = o.borrow().proto.clone();
            while let Some(q) = p {
                if q.same(&i.protos.iterator) {
                    return Ok(it.clone());
                }
                p = q.borrow().proto.clone();
            }
        }
        let state = i.array(vec![it, next]);
        Ok(make_iter(i, IterKind::Wrap, state))
    });
    let helper_proto = Obj::new(Some(iterator.clone()), Kind::Plain);
    method(interp, &helper_proto, "next", 0, array_next);
    method(interp, &helper_proto, "return", 0, |i, this, _| {
        if let Value::Object(o) = this {
            let state = match &mut o.borrow_mut().kind {
                Kind::Iter(d) => {
                    d.done = true;
                    Some(d.target.clone())
                }
                _ => None,
            };
            if let Some(state) = state {
                let source = i.get_key(&state, &PropKey::Index(0))?;
                if source.is_object() {
                    i.iterator_close(&source)?;
                }
            }
        }
        Ok(i.iter_result(Value::Undefined, true))
    });
    helper_proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("Iterator Helper"), shape::CONFIGURABLE);
    interp.helper_proto = Some(helper_proto);
    method(interp, &iterator, "map", 1, |i, this, a| {
        let f = arg(a, 0);
        if !f.is_callable() {
            return i.type_error("Iterator.prototype.map: mapper is not a function");
        }
        helper(i, this, Helper::Map, f)
    });
    method(interp, &iterator, "filter", 1, |i, this, a| {
        let f = arg(a, 0);
        if !f.is_callable() {
            return i.type_error("Iterator.prototype.filter: predicate is not a function");
        }
        helper(i, this, Helper::Filter, f)
    });
    method(interp, &iterator, "flatMap", 1, |i, this, a| {
        let f = arg(a, 0);
        if !f.is_callable() {
            return i.type_error("Iterator.prototype.flatMap: mapper is not a function");
        }
        helper(i, this, Helper::FlatMap, f)
    });
    method(interp, &iterator, "take", 1, |i, this, a| {
        let n = i.to_number(&arg(a, 0))?;
        if n.is_nan() || n < 0.0 {
            return i.throw("RangeError", "Iterator.prototype.take: limit must be a non-negative number");
        }
        helper(i, this, Helper::Take, Value::Number(libm::trunc(n)))
    });
    method(interp, &iterator, "drop", 1, |i, this, a| {
        let n = i.to_number(&arg(a, 0))?;
        if n.is_nan() || n < 0.0 {
            return i.throw("RangeError", "Iterator.prototype.drop: limit must be a non-negative number");
        }
        helper(i, this, Helper::Drop, Value::Number(libm::trunc(n)))
    });
    method(interp, &iterator, "toArray", 0, |i, this, _| {
        let (it, next) = iterated(i, this)?;
        let mut out = Vec::new();
        while let Some(v) = i.iterator_step(&it, &next)? {
            out.push(v);
        }
        Ok(i.array(out))
    });
    method(interp, &iterator, "forEach", 1, |i, this, a| {
        let (it, next) = iterated(i, this)?;
        let f = arg(a, 0);
        let mut n = 0;
        while let Some(v) = i.iterator_step(&it, &next)? {
            i.call(&f, Value::Undefined, vec![v, Value::Number(n as f64)])?;
            n += 1;
        }
        Ok(Value::Undefined)
    });
    method(interp, &iterator, "reduce", 1, |i, this, a| {
        let (it, next) = iterated(i, this)?;
        let f = arg(a, 0);
        let mut n = 0;
        let mut acc = if a.len() > 1 {
            a[1].clone()
        } else {
            match i.iterator_step(&it, &next)? {
                Some(v) => {
                    n = 1;
                    v
                }
                None => return i.type_error("Reduce of empty iterator with no initial value"),
            }
        };
        while let Some(v) = i.iterator_step(&it, &next)? {
            acc = i.call(&f, Value::Undefined, vec![acc, v, Value::Number(n as f64)])?;
            n += 1;
        }
        Ok(acc)
    });
    for (name, want, finds) in [("some", true, false), ("every", false, false), ("find", true, true)] {
        let f: Native = match (want, finds) {
            (true, false) => |i, this, a| {
                let (it, next) = iterated(i, this)?;
                let mut n = 0;
                while let Some(v) = i.iterator_step(&it, &next)? {
                    if truthy(&i.call(&arg(a, 0), Value::Undefined, vec![v, Value::Number(n as f64)])?) {
                        i.iterator_close(&it)?;
                        return Ok(Value::Bool(true));
                    }
                    n += 1;
                }
                Ok(Value::Bool(false))
            },
            (false, _) => |i, this, a| {
                let (it, next) = iterated(i, this)?;
                let mut n = 0;
                while let Some(v) = i.iterator_step(&it, &next)? {
                    if !truthy(&i.call(&arg(a, 0), Value::Undefined, vec![v, Value::Number(n as f64)])?) {
                        i.iterator_close(&it)?;
                        return Ok(Value::Bool(false));
                    }
                    n += 1;
                }
                Ok(Value::Bool(true))
            },
            _ => |i, this, a| {
                let (it, next) = iterated(i, this)?;
                let mut n = 0;
                while let Some(v) = i.iterator_step(&it, &next)? {
                    if truthy(&i.call(&arg(a, 0), Value::Undefined, vec![v.clone(), Value::Number(n as f64)])?) {
                        i.iterator_close(&it)?;
                        return Ok(v);
                    }
                    n += 1;
                }
                Ok(Value::Undefined)
            },
        };
        method(interp, &iterator, name, 1, f);
    }
    iterator.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("Iterator"), shape::CONFIGURABLE | shape::WRITABLE);
}
