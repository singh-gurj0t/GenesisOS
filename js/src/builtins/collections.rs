//! Map, Set, WeakMap, WeakSet, WeakRef and FinalizationRegistry.
//!
//! A WeakMap keeps its values on the keys themselves (each object has a
//! small list of "values WeakMaps keep for me"), so a value lives exactly
//! as long as its key: what ephemerons promise, without the collector
//! needing to know.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;

use super::{arg, getter, method};
use crate::interp::{Interp, Thrown, strict_equals};
use crate::shape;
use crate::value::*;

fn this_map(interp: &Interp, this: &Value, set: bool) -> Thrown<Obj> {
    if let Value::Object(o) = this {
        let ok = match &o.borrow().kind {
            Kind::Map(_) => !set,
            Kind::Set(_) => set,
            _ => false,
        };
        if ok {
            return Ok(o.clone());
        }
    }
    interp.type_error(if set { "Method Set.prototype method called on incompatible receiver" } else { "Method Map.prototype method called on incompatible receiver" })
}

fn with_data<T>(o: &Obj, f: impl FnOnce(&mut MapData) -> T) -> T {
    let mut b = o.borrow_mut();
    match &mut b.kind {
        Kind::Map(m) | Kind::Set(m) => f(m),
        _ => f(&mut MapData::default()),
    }
}

/// Whether a value can be a WeakMap key (objects, and symbols that
/// aren't registered).
fn can_be_weak(v: &Value) -> bool {
    match v {
        Value::Object(_) => true,
        Value::Symbol(s) => !s.0.registered,
        _ => false,
    }
}

fn weak_id(interp: &Interp, this: &Value, set: bool) -> Thrown<u32> {
    if let Value::Object(o) = this {
        match &o.borrow().kind {
            Kind::WeakMap(id) if !set => return Ok(*id),
            Kind::WeakSet(id) if set => return Ok(*id),
            _ => {}
        }
    }
    interp.type_error(if set { "WeakSet method called on incompatible receiver" } else { "WeakMap method called on incompatible receiver" })
}

fn weak_get(key: &Obj, id: u32) -> Option<Value> {
    key.borrow().extra.as_ref()?.weak_values.iter().find(|(m, _)| *m == id).map(|(_, v)| v.clone())
}

fn weak_set(key: &Obj, id: u32, value: Value) {
    let mut b = key.borrow_mut();
    let extra = b.extra.get_or_insert_with(Default::default);
    match extra.weak_values.iter_mut().find(|(m, _)| *m == id) {
        Some(entry) => entry.1 = value,
        None => extra.weak_values.push((id, value)),
    }
}

fn weak_delete(key: &Obj, id: u32) -> bool {
    let mut b = key.borrow_mut();
    let Some(extra) = b.extra.as_mut() else { return false };
    let before = extra.weak_values.len();
    extra.weak_values.retain(|(m, _)| *m != id);
    before != extra.weak_values.len()
}

/// Symbols used as weak keys keep their values in a side table of the
/// map (they can't be freed by refcount anyway once registered there).
fn symbol_key_holder(interp: &mut Interp, sym: &Sym) -> Obj {
    if let Some(o) = interp.symbol_holders.iter().find(|(s, _)| s.same(sym)).map(|(_, o)| o.clone()) {
        return o;
    }
    let o = Obj::new(None, Kind::Plain);
    interp.symbol_holders.push((sym.clone(), o.clone()));
    o
}

fn weak_key(interp: &mut Interp, v: &Value) -> Option<Obj> {
    match v {
        Value::Object(o) => Some(o.clone()),
        Value::Symbol(s) if !s.0.registered => Some(symbol_key_holder(interp, s)),
        _ => None,
    }
}

/// Runs FinalizationRegistry callbacks for targets that are gone.
pub fn run_finalizers(interp: &mut Interp) {
    let registries: Vec<Obj> = interp.finalizers.iter().filter_map(|w| w.upgrade().map(Obj)).collect();
    interp.finalizers.retain(|w| w.strong_count() > 0);
    for r in registries {
        let (callback, dead) = {
            let mut b = r.borrow_mut();
            let Kind::FinalizationRegistry(f) = &mut b.kind else { continue };
            let mut dead = Vec::new();
            f.cells.retain(|(target, held, _)| {
                if target.strong_count() == 0 {
                    dead.push(held.clone());
                    false
                } else {
                    true
                }
            });
            (f.callback.clone(), dead)
        };
        for held in dead {
            interp.queue.jobs.push_back(crate::promise::Job::Call { function: callback.clone(), this: Value::Undefined, args: vec![held] });
        }
    }
}

fn fill_from(interp: &mut Interp, target: &Value, iterable: &Value, adder: &str, pairs: bool) -> Thrown<()> {
    if iterable.is_nullish() {
        return Ok(());
    }
    let add = interp.get(target, adder)?;
    if !add.is_callable() {
        return interp.type_error(alloc::format!("'{adder}' returned for property 'add' of object is not a function"));
    }
    for item in interp.iterate(iterable)? {
        if pairs {
            if !item.is_object() {
                let what = interp.display(&item);
                return interp.type_error(alloc::format!("Iterator value {what} is not an entry object"));
            }
            let k = interp.get_key(&item, &PropKey::Index(0))?;
            let v = interp.get_key(&item, &PropKey::Index(1))?;
            interp.call(&add, target.clone(), vec![k, v])?;
        } else {
            interp.call(&add, target.clone(), vec![item])?;
        }
    }
    Ok(())
}

pub fn install(interp: &mut Interp) {
    // Map.
    let proto = interp.protos.map.clone();
    let ctor = super::constructor(
        interp,
        "Map",
        0,
        |i, this, a| {
            let Value::Object(o) = this else { return i.type_error("Constructor Map requires 'new'") };
            if i.new_target.is_undefined() {
                return i.type_error("Constructor Map requires 'new'");
            }
            o.borrow_mut().kind = Kind::Map(Box::default());
            fill_from(i, this, &arg(a, 0), "set", true)?;
            Ok(this.clone())
        },
        &proto,
    );
    let species = interp.native("get [Symbol.species]", 0, |_, this, _| Ok(this.clone()));
    interp.define_accessor_key(&ctor, PropKey::Sym(interp.sym.species.clone()), Some(Value::Object(species)), None, false);
    method(interp, &proto, "get", 1, |i, this, a| {
        let o = this_map(i, this, false)?;
        let key = arg(a, 0);
        Ok(with_data(&o, |m| m.get(&key).cloned()).unwrap_or(Value::Undefined))
    });
    method(interp, &proto, "set", 2, |i, this, a| {
        let o = this_map(i, this, false)?;
        with_data(&o, |m| m.set(arg(a, 0), arg(a, 1)));
        Ok(this.clone())
    });
    method(interp, &proto, "has", 1, |i, this, a| {
        let o = this_map(i, this, false)?;
        let key = arg(a, 0);
        Ok(Value::Bool(with_data(&o, |m| m.find(&key).is_some())))
    });
    method(interp, &proto, "delete", 1, |i, this, a| {
        let o = this_map(i, this, false)?;
        let key = arg(a, 0);
        Ok(Value::Bool(with_data(&o, |m| m.remove(&key))))
    });
    method(interp, &proto, "clear", 0, |i, this, _| {
        let o = this_map(i, this, false)?;
        with_data(&o, |m| m.clear());
        Ok(Value::Undefined)
    });
    getter(interp, &proto, "size", |i, this, _| {
        let o = this_map(i, this, false)?;
        Ok(Value::Number(with_data(&o, |m| m.live) as f64))
    });
    method(interp, &proto, "forEach", 1, |i, this, a| {
        let o = this_map(i, this, false)?;
        let f = arg(a, 0);
        if !f.is_callable() {
            let what = i.display(&f);
            return i.type_error(alloc::format!("{what} is not a function"));
        }
        let mut at = 0;
        loop {
            let entry = with_data(&o, |m| {
                while at < m.entries.len() && m.entries[at].is_none() {
                    at += 1;
                }
                m.entries.get(at).cloned().flatten()
            });
            let Some((k, v)) = entry else { break };
            at += 1;
            i.call(&f, arg(a, 1), vec![v, k, this.clone()])?;
        }
        Ok(Value::Undefined)
    });
    let entries = method(interp, &proto, "entries", 0, |i, this, _| {
        let o = this_map(i, this, false)?;
        Ok(super::iter::make_iter(i, super::iter::IterKind::MapEntries, Value::Object(o)))
    });
    method(interp, &proto, "keys", 0, |i, this, _| {
        let o = this_map(i, this, false)?;
        Ok(super::iter::make_iter(i, super::iter::IterKind::MapKeys, Value::Object(o)))
    });
    method(interp, &proto, "values", 0, |i, this, _| {
        let o = this_map(i, this, false)?;
        Ok(super::iter::make_iter(i, super::iter::IterKind::MapValues, Value::Object(o)))
    });
    proto.define_key(PropKey::Sym(interp.sym.iterator.clone()), Value::Object(entries), shape::HIDDEN);
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("Map"), shape::CONFIGURABLE);

    // Set.
    let proto = interp.protos.set.clone();
    let ctor = super::constructor(
        interp,
        "Set",
        0,
        |i, this, a| {
            let Value::Object(o) = this else { return i.type_error("Constructor Set requires 'new'") };
            if i.new_target.is_undefined() {
                return i.type_error("Constructor Set requires 'new'");
            }
            o.borrow_mut().kind = Kind::Set(Box::default());
            // Arrays of values quickly.
            if let Value::Object(src) = arg(a, 0)
                && let Kind::Array(items) = &src.borrow().kind
                && i.array_iteration_untouched(&src)
                && i.protos.set.borrow().props.find_str("add").is_some()
            {
                let items = items.clone();
                with_data(o, |m| {
                    for v in items {
                        m.set(v, Value::Undefined);
                    }
                });
                return Ok(this.clone());
            }
            fill_from(i, this, &arg(a, 0), "add", false)?;
            Ok(this.clone())
        },
        &proto,
    );
    let species = interp.native("get [Symbol.species]", 0, |_, this, _| Ok(this.clone()));
    interp.define_accessor_key(&ctor, PropKey::Sym(interp.sym.species.clone()), Some(Value::Object(species)), None, false);
    method(interp, &proto, "add", 1, |i, this, a| {
        let o = this_map(i, this, true)?;
        let v = arg(a, 0);
        with_data(&o, |m| {
            if m.find(&v).is_none() {
                m.set(v, Value::Undefined);
            }
        });
        Ok(this.clone())
    });
    method(interp, &proto, "has", 1, |i, this, a| {
        let o = this_map(i, this, true)?;
        let key = arg(a, 0);
        Ok(Value::Bool(with_data(&o, |m| m.find(&key).is_some())))
    });
    method(interp, &proto, "delete", 1, |i, this, a| {
        let o = this_map(i, this, true)?;
        let key = arg(a, 0);
        Ok(Value::Bool(with_data(&o, |m| m.remove(&key))))
    });
    method(interp, &proto, "clear", 0, |i, this, _| {
        let o = this_map(i, this, true)?;
        with_data(&o, |m| m.clear());
        Ok(Value::Undefined)
    });
    getter(interp, &proto, "size", |i, this, _| {
        let o = this_map(i, this, true)?;
        Ok(Value::Number(with_data(&o, |m| m.live) as f64))
    });
    method(interp, &proto, "forEach", 1, |i, this, a| {
        let o = this_map(i, this, true)?;
        let f = arg(a, 0);
        if !f.is_callable() {
            let what = i.display(&f);
            return i.type_error(alloc::format!("{what} is not a function"));
        }
        let mut at = 0;
        loop {
            let entry = with_data(&o, |m| {
                while at < m.entries.len() && m.entries[at].is_none() {
                    at += 1;
                }
                m.entries.get(at).cloned().flatten()
            });
            let Some((k, _)) = entry else { break };
            at += 1;
            i.call(&f, arg(a, 1), vec![k.clone(), k, this.clone()])?;
        }
        Ok(Value::Undefined)
    });
    let values = method(interp, &proto, "values", 0, |i, this, _| {
        let o = this_map(i, this, true)?;
        Ok(super::iter::make_iter(i, super::iter::IterKind::SetValues, Value::Object(o)))
    });
    proto.define("keys", Value::Object(values.clone()), false);
    method(interp, &proto, "entries", 0, |i, this, _| {
        let o = this_map(i, this, true)?;
        Ok(super::iter::make_iter(i, super::iter::IterKind::SetEntries, Value::Object(o)))
    });
    proto.define_key(PropKey::Sym(interp.sym.iterator.clone()), Value::Object(values), shape::HIDDEN);
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("Set"), shape::CONFIGURABLE);
    // The set operations (ES2025).
    fn other_values(i: &mut Interp, other: &Value) -> Thrown<Vec<Value>> {
        if let Value::Object(o) = other
            && let Kind::Set(m) | Kind::Map(m) = &o.borrow().kind
        {
            return Ok(m.entries.iter().flatten().map(|(k, _)| k.clone()).collect());
        }
        let keys = i.invoke(other, "keys", Vec::new())?;
        let next = i.get(&keys, "next")?;
        let mut out = Vec::new();
        while let Some(v) = i.iterator_step(&keys, &next)? {
            out.push(v);
        }
        Ok(out)
    }
    fn mine(o: &Obj) -> Vec<Value> {
        with_data(o, |m| m.entries.iter().flatten().map(|(k, _)| k.clone()).collect())
    }
    fn new_set(i: &mut Interp, values: Vec<Value>) -> Value {
        let s = Obj::new(Some(i.protos.set.clone()), Kind::Set(Box::default()));
        with_data(&s, |m| {
            for v in values {
                if m.find(&v).is_none() {
                    m.set(v, Value::Undefined);
                }
            }
        });
        Value::Object(s)
    }
    method(interp, &proto, "union", 1, |i, this, a| {
        let o = this_map(i, this, true)?;
        let mut all = mine(&o);
        all.extend(other_values(i, &arg(a, 0))?);
        Ok(new_set(i, all))
    });
    method(interp, &proto, "intersection", 1, |i, this, a| {
        let o = this_map(i, this, true)?;
        let other = other_values(i, &arg(a, 0))?;
        let kept: Vec<Value> = mine(&o).into_iter().filter(|v| other.iter().any(|w| crate::interp::same_value_zero(v, w))).collect();
        Ok(new_set(i, kept))
    });
    method(interp, &proto, "difference", 1, |i, this, a| {
        let o = this_map(i, this, true)?;
        let other = other_values(i, &arg(a, 0))?;
        let kept: Vec<Value> = mine(&o).into_iter().filter(|v| !other.iter().any(|w| crate::interp::same_value_zero(v, w))).collect();
        Ok(new_set(i, kept))
    });
    method(interp, &proto, "symmetricDifference", 1, |i, this, a| {
        let o = this_map(i, this, true)?;
        let other = other_values(i, &arg(a, 0))?;
        let me = mine(&o);
        let mut kept: Vec<Value> = me.iter().filter(|v| !other.iter().any(|w| crate::interp::same_value_zero(v, w))).cloned().collect();
        kept.extend(other.iter().filter(|v| !me.iter().any(|w| crate::interp::same_value_zero(v, w))).cloned());
        Ok(new_set(i, kept))
    });
    method(interp, &proto, "isSubsetOf", 1, |i, this, a| {
        let o = this_map(i, this, true)?;
        let other = other_values(i, &arg(a, 0))?;
        Ok(Value::Bool(mine(&o).iter().all(|v| other.iter().any(|w| crate::interp::same_value_zero(v, w)))))
    });
    method(interp, &proto, "isSupersetOf", 1, |i, this, a| {
        let o = this_map(i, this, true)?;
        let other = other_values(i, &arg(a, 0))?;
        let me = mine(&o);
        Ok(Value::Bool(other.iter().all(|v| me.iter().any(|w| crate::interp::same_value_zero(v, w)))))
    });
    method(interp, &proto, "isDisjointFrom", 1, |i, this, a| {
        let o = this_map(i, this, true)?;
        let other = other_values(i, &arg(a, 0))?;
        let me = mine(&o);
        Ok(Value::Bool(!other.iter().any(|v| me.iter().any(|w| crate::interp::same_value_zero(v, w)))))
    });

    // WeakMap.
    let proto = interp.protos.weakmap.clone();
    super::constructor(
        interp,
        "WeakMap",
        0,
        |i, this, a| {
            let Value::Object(o) = this else { return i.type_error("Constructor WeakMap requires 'new'") };
            if i.new_target.is_undefined() {
                return i.type_error("Constructor WeakMap requires 'new'");
            }
            let id = i.next_weak_id;
            i.next_weak_id += 1;
            o.borrow_mut().kind = Kind::WeakMap(id);
            fill_from(i, this, &arg(a, 0), "set", true)?;
            Ok(this.clone())
        },
        &proto,
    );
    method(interp, &proto, "get", 1, |i, this, a| {
        let id = weak_id(i, this, false)?;
        let key = arg(a, 0);
        Ok(weak_key(i, &key).and_then(|k| weak_get(&k, id)).unwrap_or(Value::Undefined))
    });
    method(interp, &proto, "set", 2, |i, this, a| {
        let id = weak_id(i, this, false)?;
        let key = arg(a, 0);
        if !can_be_weak(&key) {
            let what = i.display(&key);
            return i.type_error(alloc::format!("Invalid value used as weak map key: {what}"));
        }
        if let Some(k) = weak_key(i, &key) {
            weak_set(&k, id, arg(a, 1));
        }
        Ok(this.clone())
    });
    method(interp, &proto, "has", 1, |i, this, a| {
        let id = weak_id(i, this, false)?;
        let key = arg(a, 0);
        Ok(Value::Bool(weak_key(i, &key).is_some_and(|k| weak_get(&k, id).is_some())))
    });
    method(interp, &proto, "delete", 1, |i, this, a| {
        let id = weak_id(i, this, false)?;
        let key = arg(a, 0);
        Ok(Value::Bool(weak_key(i, &key).is_some_and(|k| weak_delete(&k, id))))
    });
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("WeakMap"), shape::CONFIGURABLE);

    // WeakSet.
    let proto = interp.protos.weakset.clone();
    super::constructor(
        interp,
        "WeakSet",
        0,
        |i, this, a| {
            let Value::Object(o) = this else { return i.type_error("Constructor WeakSet requires 'new'") };
            if i.new_target.is_undefined() {
                return i.type_error("Constructor WeakSet requires 'new'");
            }
            let id = i.next_weak_id;
            i.next_weak_id += 1;
            o.borrow_mut().kind = Kind::WeakSet(id);
            fill_from(i, this, &arg(a, 0), "add", false)?;
            Ok(this.clone())
        },
        &proto,
    );
    method(interp, &proto, "add", 1, |i, this, a| {
        let id = weak_id(i, this, true)?;
        let key = arg(a, 0);
        if !can_be_weak(&key) {
            let what = i.display(&key);
            return i.type_error(alloc::format!("Invalid value used in weak set: {what}"));
        }
        if let Some(k) = weak_key(i, &key) {
            weak_set(&k, id, Value::Bool(true));
        }
        Ok(this.clone())
    });
    method(interp, &proto, "has", 1, |i, this, a| {
        let id = weak_id(i, this, true)?;
        let key = arg(a, 0);
        Ok(Value::Bool(weak_key(i, &key).is_some_and(|k| weak_get(&k, id).is_some())))
    });
    method(interp, &proto, "delete", 1, |i, this, a| {
        let id = weak_id(i, this, true)?;
        let key = arg(a, 0);
        Ok(Value::Bool(weak_key(i, &key).is_some_and(|k| weak_delete(&k, id))))
    });
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("WeakSet"), shape::CONFIGURABLE);

    // WeakRef.
    let proto = interp.protos.weakref.clone();
    super::constructor(
        interp,
        "WeakRef",
        1,
        |i, this, a| {
            let Value::Object(o) = this else { return i.type_error("Constructor WeakRef requires 'new'") };
            let Value::Object(target) = arg(a, 0) else { return i.type_error("WeakRef: target must be an object") };
            if i.new_target.is_undefined() {
                return i.type_error("Constructor WeakRef requires 'new'");
            }
            o.borrow_mut().kind = Kind::WeakRef(target.downgrade());
            Ok(this.clone())
        },
        &proto,
    );
    method(interp, &proto, "deref", 0, |i, this, _| {
        if let Value::Object(o) = this
            && let Kind::WeakRef(w) = &o.borrow().kind
        {
            return Ok(w.upgrade().map_or(Value::Undefined, |r| Value::Object(Obj(r))));
        }
        i.type_error("WeakRef.prototype.deref called on incompatible receiver")
    });
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("WeakRef"), shape::CONFIGURABLE);

    // FinalizationRegistry.
    let proto = interp.protos.finalization.clone();
    super::constructor(
        interp,
        "FinalizationRegistry",
        1,
        |i, this, a| {
            let Value::Object(o) = this else { return i.type_error("Constructor FinalizationRegistry requires 'new'") };
            let callback = arg(a, 0);
            if !callback.is_callable() || i.new_target.is_undefined() {
                return i.type_error("FinalizationRegistry: cleanup must be callable");
            }
            o.borrow_mut().kind = Kind::FinalizationRegistry(Box::new(Finalizers { callback, cells: Vec::new() }));
            i.finalizers.push(o.downgrade());
            Ok(this.clone())
        },
        &proto,
    );
    method(interp, &proto, "register", 2, |i, this, a| {
        let Value::Object(target) = arg(a, 0) else { return i.type_error("FinalizationRegistry.prototype.register: target must be an object") };
        if strict_equals(&arg(a, 0), &arg(a, 1)) {
            return i.type_error("FinalizationRegistry.prototype.register: target and holdings must not be same");
        }
        if let Value::Object(o) = this
            && let Kind::FinalizationRegistry(f) = &mut o.borrow_mut().kind
        {
            f.cells.push((target.downgrade(), arg(a, 1), arg(a, 2)));
        }
        Ok(Value::Undefined)
    });
    method(interp, &proto, "unregister", 1, |i, this, a| {
        let token = arg(a, 0);
        if !can_be_weak(&token) {
            return i.type_error("Invalid unregisterToken");
        }
        let mut removed = false;
        if let Value::Object(o) = this
            && let Kind::FinalizationRegistry(f) = &mut o.borrow_mut().kind
        {
            let before = f.cells.len();
            f.cells.retain(|(_, _, t)| !strict_equals(t, &token));
            removed = before != f.cells.len();
        }
        Ok(Value::Bool(removed))
    });
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("FinalizationRegistry"), shape::CONFIGURABLE);
}
