//! Proxy (every internal operation can be trapped by the handler) and
//! Reflect (those operations as functions).

use alloc::boxed::Box;
use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use super::{arg, method};
use crate::interp::{Interp, PropDesc, Thrown, truthy};
use crate::shape;
use crate::value::*;

/// The handler's trap `name`, if it has one.
fn trap(interp: &mut Interp, handler: &Obj, name: &str) -> Thrown<Option<Value>> {
    let t = interp.get(&Value::Object(handler.clone()), name)?;
    if t.is_nullish() {
        return Ok(None);
    }
    if !t.is_callable() {
        let what = interp.display(&t);
        return interp.type_error(format!("{what} returned for property '{name}' of object '#<Object>' is not a function"));
    }
    Ok(Some(t))
}

fn revoked<T>(interp: &Interp, op: &str) -> Thrown<T> {
    interp.type_error(format!("Cannot perform '{op}' on a proxy that has been revoked"))
}

pub fn is_array_proxy(o: &Obj) -> bool {
    let mut current = o.clone();
    for _ in 0..1000 {
        let next = match &current.borrow().kind {
            Kind::Proxy(Some(p)) => p.target.clone(),
            Kind::Array(_) => return true,
            _ => return false,
        };
        current = next;
    }
    false
}

fn check_handler(interp: &Interp, handler: &Obj) -> Thrown<()> {
    if let Kind::Proxy(None) = handler.borrow().kind {
        return revoked(interp, "trap");
    }
    Ok(())
}

pub fn get(interp: &mut Interp, target: &Obj, handler: &Obj, key: &PropKey, receiver: &Value) -> Thrown<Value> {
    check_handler(interp, handler)?;
    if key.is_private() {
        return Ok(Value::Undefined);
    }
    match trap(interp, handler, "get")? {
        Some(t) => interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone()), key.to_value(), receiver.clone()]),
        None => interp.get_with(target, key, receiver),
    }
}

pub fn set(interp: &mut Interp, target: &Obj, handler: &Obj, key: PropKey, value: Value, receiver: &Value) -> Thrown<bool> {
    check_handler(interp, handler)?;
    match trap(interp, handler, "set")? {
        Some(t) => {
            let r = interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone()), key.to_value(), value, receiver.clone()])?;
            Ok(truthy(&r))
        }
        None => interp.set_with(target, key, value, receiver),
    }
}

pub fn has(interp: &mut Interp, target: &Obj, handler: &Obj, key: &PropKey) -> Thrown<bool> {
    check_handler(interp, handler)?;
    match trap(interp, handler, "has")? {
        Some(t) => {
            let r = interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone()), key.to_value()])?;
            Ok(truthy(&r))
        }
        None => interp.has_key(target, key),
    }
}

pub fn delete(interp: &mut Interp, target: &Obj, handler: &Obj, key: &PropKey) -> Thrown<bool> {
    check_handler(interp, handler)?;
    match trap(interp, handler, "deleteProperty")? {
        Some(t) => {
            let r = interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone()), key.to_value()])?;
            Ok(truthy(&r))
        }
        None => interp.delete_key(target, key),
    }
}

pub fn get_own_property(interp: &mut Interp, target: &Obj, handler: &Obj, key: &PropKey) -> Thrown<Option<PropDesc>> {
    check_handler(interp, handler)?;
    match trap(interp, handler, "getOwnPropertyDescriptor")? {
        Some(t) => {
            let r = interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone()), key.to_value()])?;
            if r.is_undefined() {
                return Ok(None);
            }
            if !r.is_object() {
                return interp.type_error("getOwnPropertyDescriptor trap returned neither object nor undefined");
            }
            let mut d = super::object::to_descriptor(interp, &r)?;
            // Complete it.
            if !d.is_accessor() {
                d.value.get_or_insert(Value::Undefined);
                d.writable.get_or_insert(false);
            }
            d.enumerable.get_or_insert(false);
            d.configurable.get_or_insert(false);
            Ok(Some(d))
        }
        None => interp.get_own_property(target, key),
    }
}

pub fn define(interp: &mut Interp, target: &Obj, handler: &Obj, key: PropKey, desc: PropDesc) -> Thrown<bool> {
    check_handler(interp, handler)?;
    match trap(interp, handler, "defineProperty")? {
        Some(t) => {
            let d = super::object::from_descriptor(interp, &desc);
            // Only the fields given.
            if let Value::Object(o) = &d {
                for (name, present) in [("value", desc.value.is_some()), ("writable", desc.writable.is_some()), ("get", desc.get.is_some()), ("set", desc.set.is_some()), ("enumerable", desc.enumerable.is_some()), ("configurable", desc.configurable.is_some())] {
                    if !present {
                        o.borrow_mut().remove_own(&PropKey::from_str(name));
                    }
                }
            }
            let r = interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone()), key.to_value(), d])?;
            Ok(truthy(&r))
        }
        None => interp.define_own_property(target, key, desc),
    }
}

pub fn own_keys(interp: &mut Interp, target: &Obj, handler: &Obj) -> Thrown<Vec<PropKey>> {
    check_handler(interp, handler)?;
    match trap(interp, handler, "ownKeys")? {
        Some(t) => {
            let r = interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone())])?;
            let list = interp.list_from_array_like(&r)?;
            let mut keys = Vec::new();
            for v in list {
                match &v {
                    Value::String(s) => keys.push(PropKey::from_js(s)),
                    Value::Symbol(s) => keys.push(PropKey::Sym(s.clone())),
                    _ => {
                        let what = interp.display(&v);
                        return interp.type_error(format!("{what} is not a valid property name"));
                    }
                }
            }
            Ok(keys)
        }
        None => interp.own_keys(target),
    }
}

pub fn get_prototype_of(interp: &mut Interp, target: &Obj, handler: &Obj) -> Thrown<Option<Obj>> {
    check_handler(interp, handler)?;
    match trap(interp, handler, "getPrototypeOf")? {
        Some(t) => match interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone())])? {
            Value::Object(o) => Ok(Some(o)),
            Value::Null => Ok(None),
            _ => interp.type_error("'getPrototypeOf' on proxy: trap returned neither object nor null"),
        },
        None => interp.get_prototype_of(target),
    }
}

pub fn set_prototype_of(interp: &mut Interp, target: &Obj, handler: &Obj, proto: Option<Obj>) -> Thrown<bool> {
    check_handler(interp, handler)?;
    match trap(interp, handler, "setPrototypeOf")? {
        Some(t) => {
            let p = proto.map_or(Value::Null, Value::Object);
            let r = interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone()), p])?;
            Ok(truthy(&r))
        }
        None => interp.set_prototype_of(target, proto),
    }
}

pub fn is_extensible(interp: &mut Interp, target: &Obj, handler: &Obj) -> Thrown<bool> {
    check_handler(interp, handler)?;
    match trap(interp, handler, "isExtensible")? {
        Some(t) => {
            let r = interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone())])?;
            Ok(truthy(&r))
        }
        None => interp.is_extensible(target),
    }
}

pub fn prevent_extensions(interp: &mut Interp, target: &Obj, handler: &Obj) -> Thrown<bool> {
    check_handler(interp, handler)?;
    match trap(interp, handler, "preventExtensions")? {
        Some(t) => {
            let r = interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone())])?;
            Ok(truthy(&r))
        }
        None => interp.prevent_extensions(target),
    }
}

pub fn call(interp: &mut Interp, target: &Obj, handler: &Obj, this: Value, args: &[Value]) -> Thrown<Value> {
    check_handler(interp, handler)?;
    match trap(interp, handler, "apply")? {
        Some(t) => {
            let list = interp.array(args.to_vec());
            interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone()), this, list])
        }
        None => interp.call_function(&Value::Object(target.clone()), this, args),
    }
}

pub fn construct(interp: &mut Interp, target: &Obj, handler: &Obj, args: &[Value], new_target: &Value) -> Thrown<Value> {
    check_handler(interp, handler)?;
    match trap(interp, handler, "construct")? {
        Some(t) => {
            let list = interp.array(args.to_vec());
            let r = interp.call(&t, Value::Object(handler.clone()), vec![Value::Object(target.clone()), list, new_target.clone()])?;
            if !r.is_object() {
                return interp.type_error("proxy [[Construct]] must return an object");
            }
            Ok(r)
        }
        None => interp.construct_with(&Value::Object(target.clone()), args, new_target),
    }
}

fn make_proxy(interp: &mut Interp, target: &Value, handler: &Value) -> Thrown<Obj> {
    let (Value::Object(t), Value::Object(h)) = (target, handler) else {
        return interp.type_error("Cannot create proxy with a non-object as target or handler");
    };
    let callable = t.is_callable();
    let constructor = interp.is_constructor(target);
    let p = Obj::new(None, Kind::Proxy(Some(Box::new(ProxyData { target: t.clone(), handler: h.clone(), callable, constructor }))));
    interp.gc_track(&p);
    Ok(p)
}

fn target_object(interp: &Interp, v: &Value, name: &str) -> Thrown<Obj> {
    match v {
        Value::Object(o) => Ok(o.clone()),
        _ => interp.type_error(format!("Reflect.{name} called on non-object")),
    }
}

pub fn install(interp: &mut Interp) {
    let ctor = interp.native("Proxy", 2, |i, _, a| {
        if i.new_target.is_undefined() {
            return i.type_error("Constructor Proxy requires 'new'");
        }
        Ok(Value::Object(make_proxy(i, &arg(a, 0), &arg(a, 1))?))
    });
    ctor.borrow_mut().flags |= IS_CONSTRUCTOR;
    method(interp, &ctor, "revocable", 2, |i, _, a| {
        let p = make_proxy(i, &arg(a, 0), &arg(a, 1))?;
        let revoke: Captured = |_, d, _, _| {
            if let Value::Object(p) = &d[0] {
                p.borrow_mut().kind = Kind::Proxy(None);
            }
            Ok(Value::Undefined)
        };
        let r = i.captured("", 0, revoke, vec![Value::Object(p.clone())]);
        let o = i.object();
        o.define("proxy", Value::Object(p), true);
        o.define("revoke", r, true);
        Ok(Value::Object(o))
    });
    interp.global.define("Proxy", Value::Object(ctor), false);

    let reflect = interp.object();
    method(interp, &reflect, "apply", 3, |i, _, a| {
        let f = arg(a, 0);
        if !f.is_callable() {
            let what = i.display(&f);
            return i.type_error(format!("Function.prototype.apply was called on {what}, which is not a function"));
        }
        let list = i.list_from_array_like(&arg(a, 2))?;
        i.call(&f, arg(a, 1), list)
    });
    method(interp, &reflect, "construct", 2, |i, _, a| {
        let f = arg(a, 0);
        if !i.is_constructor(&f) {
            let what = i.display(&f);
            return i.type_error(format!("{what} is not a constructor"));
        }
        let nt = if a.len() > 2 { arg(a, 2) } else { f.clone() };
        if !i.is_constructor(&nt) {
            let what = i.display(&nt);
            return i.type_error(format!("{what} is not a constructor"));
        }
        let list = i.list_from_array_like(&arg(a, 1))?;
        i.construct_with(&f, &list, &nt)
    });
    method(interp, &reflect, "defineProperty", 3, |i, _, a| {
        let o = target_object(i, &arg(a, 0), "defineProperty")?;
        let key = i.to_property_key(&arg(a, 1))?;
        let d = super::object::to_descriptor(i, &arg(a, 2))?;
        Ok(Value::Bool(i.define_own_property(&o, key, d)?))
    });
    method(interp, &reflect, "deleteProperty", 2, |i, _, a| {
        let o = target_object(i, &arg(a, 0), "deleteProperty")?;
        let key = i.to_property_key(&arg(a, 1))?;
        Ok(Value::Bool(i.delete_key(&o, &key)?))
    });
    method(interp, &reflect, "get", 2, |i, _, a| {
        let o = target_object(i, &arg(a, 0), "get")?;
        let key = i.to_property_key(&arg(a, 1))?;
        let receiver = if a.len() > 2 { arg(a, 2) } else { arg(a, 0) };
        i.get_with(&o, &key, &receiver)
    });
    method(interp, &reflect, "set", 3, |i, _, a| {
        let o = target_object(i, &arg(a, 0), "set")?;
        let key = i.to_property_key(&arg(a, 1))?;
        let receiver = if a.len() > 3 { arg(a, 3) } else { arg(a, 0) };
        Ok(Value::Bool(i.set_with(&o, key, arg(a, 2), &receiver)?))
    });
    method(interp, &reflect, "getOwnPropertyDescriptor", 2, |i, _, a| {
        let o = target_object(i, &arg(a, 0), "getOwnPropertyDescriptor")?;
        let key = i.to_property_key(&arg(a, 1))?;
        match i.get_own_property(&o, &key)? {
            Some(d) => Ok(super::object::from_descriptor(i, &d)),
            None => Ok(Value::Undefined),
        }
    });
    method(interp, &reflect, "getPrototypeOf", 1, |i, _, a| {
        let o = target_object(i, &arg(a, 0), "getPrototypeOf")?;
        Ok(i.get_prototype_of(&o)?.map_or(Value::Null, Value::Object))
    });
    method(interp, &reflect, "setPrototypeOf", 2, |i, _, a| {
        let o = target_object(i, &arg(a, 0), "setPrototypeOf")?;
        let proto = match arg(a, 1) {
            Value::Object(p) => Some(p),
            Value::Null => None,
            _ => return i.type_error("Object prototype may only be an Object or null"),
        };
        Ok(Value::Bool(i.set_prototype_of(&o, proto)?))
    });
    method(interp, &reflect, "has", 2, |i, _, a| {
        let o = target_object(i, &arg(a, 0), "has")?;
        let key = i.to_property_key(&arg(a, 1))?;
        Ok(Value::Bool(i.has_key(&o, &key)?))
    });
    method(interp, &reflect, "isExtensible", 1, |i, _, a| {
        let o = target_object(i, &arg(a, 0), "isExtensible")?;
        Ok(Value::Bool(i.is_extensible(&o)?))
    });
    method(interp, &reflect, "preventExtensions", 1, |i, _, a| {
        let o = target_object(i, &arg(a, 0), "preventExtensions")?;
        Ok(Value::Bool(i.prevent_extensions(&o)?))
    });
    method(interp, &reflect, "ownKeys", 1, |i, _, a| {
        let o = target_object(i, &arg(a, 0), "ownKeys")?;
        let keys = i.own_keys(&o)?;
        Ok(i.array(keys.iter().map(PropKey::to_value).collect()))
    });
    reflect.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("Reflect"), shape::CONFIGURABLE);
    interp.global.define("Reflect", Value::Object(reflect), false);
}
