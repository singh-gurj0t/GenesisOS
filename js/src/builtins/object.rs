//! Object: its constructor's functions (`keys`, `assign`, `freeze`,
//! `defineProperty`...) and Object.prototype's methods.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::{arg, method};
use crate::interp::{Interp, PropDesc, Thrown, truthy};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

/// A descriptor object as `Object.defineProperty` takes it.
pub fn to_descriptor(interp: &mut Interp, v: &Value) -> Thrown<PropDesc> {
    let Value::Object(_) = v else {
        let what = interp.display(v);
        return interp.type_error(format!("Property description must be an object: {what}"));
    };
    let mut d = PropDesc::default();
    let field = |i: &mut Interp, name: &str| -> Thrown<Option<Value>> {
        let o = v.as_object().unwrap().clone();
        let key = PropKey::Str(JsStr::new(name));
        if i.has_key(&o, &key)? { Ok(Some(i.get_key(v, &key)?)) } else { Ok(None) }
    };
    if let Some(e) = field(interp, "enumerable")? {
        d.enumerable = Some(truthy(&e));
    }
    if let Some(c) = field(interp, "configurable")? {
        d.configurable = Some(truthy(&c));
    }
    if let Some(value) = field(interp, "value")? {
        d.value = Some(value);
    }
    if let Some(w) = field(interp, "writable")? {
        d.writable = Some(truthy(&w));
    }
    if let Some(g) = field(interp, "get")? {
        if !g.is_undefined() && !g.is_callable() {
            let what = interp.display(&g);
            return interp.type_error(format!("Getter must be a function: {what}"));
        }
        d.get = Some(g);
    }
    if let Some(s) = field(interp, "set")? {
        if !s.is_undefined() && !s.is_callable() {
            let what = interp.display(&s);
            return interp.type_error(format!("Setter must be a function: {what}"));
        }
        d.set = Some(s);
    }
    if d.is_accessor() && d.is_data() {
        return interp.type_error("Invalid property descriptor. Cannot both specify accessors and a value or writable attribute");
    }
    Ok(d)
}

/// A descriptor as an object (`Object.getOwnPropertyDescriptor`).
pub fn from_descriptor(interp: &mut Interp, d: &PropDesc) -> Value {
    let o = interp.object();
    {
        let mut b = o.borrow_mut();
        let mut put = |k: &str, v: Value| b.define_own(PropKey::Str(JsStr::new(k)), v, shape::DEFAULT);
        if d.is_accessor() {
            put("get", d.get.clone().unwrap_or(Value::Undefined));
            put("set", d.set.clone().unwrap_or(Value::Undefined));
        } else {
            put("value", d.value.clone().unwrap_or(Value::Undefined));
            put("writable", Value::Bool(d.writable == Some(true)));
        }
        put("enumerable", Value::Bool(d.enumerable == Some(true)));
        put("configurable", Value::Bool(d.configurable == Some(true)));
    }
    Value::Object(o)
}

fn define_properties(interp: &mut Interp, target: &Obj, props: &Value) -> Thrown<()> {
    let source = interp.to_object(props)?;
    let keys = interp.own_keys(&source)?;
    let mut list = Vec::new();
    for k in keys {
        if let Some(d) = interp.get_own_property(&source, &k)?
            && d.enumerable == Some(true)
        {
            let v = interp.get_with(&source, &k, &Value::Object(source.clone()))?;
            list.push((k, to_descriptor(interp, &v)?));
        }
    }
    for (k, d) in list {
        if !interp.define_own_property(target, k.clone(), d)? {
            return interp.type_error(format!("Cannot redefine property: {}", k.display()));
        }
    }
    Ok(())
}

/// Own enumerable string keys (`Object.keys`).
pub fn enumerable_keys(interp: &mut Interp, o: &Obj) -> Thrown<Vec<PropKey>> {
    // Plain objects quickly.
    let quick = {
        let b = o.borrow();
        if matches!(b.kind, Kind::Plain | Kind::Error) && b.flags & FROZEN == 0 {
            let mut indexes = Vec::new();
            let mut keys = Vec::with_capacity(b.props.len());
            b.props.each(|k, f, _| {
                if f & shape::ENUMERABLE != 0 {
                    match k {
                        PropKey::Index(i) => indexes.push(*i),
                        PropKey::Str(_) => keys.push(k.clone()),
                        PropKey::Sym(_) => {}
                    }
                }
            });
            if indexes.is_empty() {
                Some(keys)
            } else {
                indexes.sort_unstable();
                let mut out: Vec<PropKey> = indexes.into_iter().map(PropKey::Index).collect();
                out.extend(keys);
                Some(out)
            }
        } else {
            None
        }
    };
    if let Some(keys) = quick {
        return Ok(keys);
    }
    let keys = interp.own_keys(o)?;
    let mut out = Vec::new();
    for k in keys {
        if k.is_symbol() {
            continue;
        }
        if let Some(d) = interp.get_own_property(o, &k)?
            && d.enumerable == Some(true)
        {
            out.push(k);
        }
    }
    Ok(out)
}

fn integrity(interp: &mut Interp, o: &Obj, frozen: bool) -> Thrown<()> {
    let is_proxy = matches!(o.borrow().kind, Kind::Proxy(_));
    if is_proxy {
        // Through the traps: each property, then no more.
        let keys = interp.own_keys(o)?;
        for k in keys {
            let mut d = PropDesc { configurable: Some(false), ..Default::default() };
            if frozen
                && let Some(cur) = interp.get_own_property(o, &k)?
                && !cur.is_accessor()
            {
                d.writable = Some(false);
            }
            interp.define_own_property(o, k, d)?;
        }
        interp.prevent_extensions(o)?;
        return Ok(());
    }
    let mut b = o.borrow_mut();
    b.flags &= !EXTENSIBLE;
    b.flags |= if frozen { FROZEN | SEALED } else { SEALED };
    if b.flags & IS_PROTO != 0 {
        proto_changed();
    }
    Ok(())
}

fn test_integrity(interp: &mut Interp, o: &Obj, frozen: bool) -> Thrown<bool> {
    if interp.is_extensible(o)? {
        return Ok(false);
    }
    {
        let b = o.borrow();
        if b.flags & FROZEN != 0 || (!frozen && b.flags & SEALED != 0) {
            return Ok(true);
        }
    }
    let keys = interp.own_keys(o)?;
    for k in keys {
        if let Some(d) = interp.get_own_property(o, &k)? {
            if d.configurable == Some(true) {
                return Ok(false);
            }
            if frozen && d.is_data() && d.writable == Some(true) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// `Object.prototype.toString`'s "[object Type]".
pub fn to_string_tag(interp: &mut Interp, this: &Value) -> Thrown<String> {
    let builtin = match this {
        Value::Undefined => return Ok(String::from("[object Undefined]")),
        Value::Null => return Ok(String::from("[object Null]")),
        Value::Object(o) => {
            let b = o.borrow();
            match &b.kind {
                Kind::Array(_) => "Array",
                Kind::Function(_) => "Function",
                Kind::Proxy(Some(p)) if p.callable => "Function",
                Kind::Error => "Error",
                Kind::Boxed(Value::Bool(_)) => "Boolean",
                Kind::Boxed(Value::Number(_)) => "Number",
                Kind::Boxed(Value::String(_)) => "String",
                Kind::Date(_) => "Date",
                Kind::RegExp(_) => "RegExp",
                Kind::Arguments(_) => "Arguments",
                _ => "Object",
            }
        }
        Value::Bool(_) => "Boolean",
        Value::Number(_) => "Number",
        Value::String(_) => "String",
        _ => "Object",
    };
    let tag = interp.get_key(this, &PropKey::Sym(interp.sym.to_string_tag.clone()))?;
    Ok(match tag {
        Value::String(t) => format!("[object {t}]"),
        _ => format!("[object {builtin}]"),
    })
}

pub fn install(interp: &mut Interp) {
    let proto = interp.protos.object.clone();
    let ctor = super::constructor(
        interp,
        "Object",
        1,
        |i, this, a| {
            // `new Object()` from a subclass makes that subclass's object.
            if let Value::Object(nt) = &i.new_target
                && !nt.same(&i.intrinsics_object_ctor())
                && let Value::Object(_) = this
            {
                return Ok(this.clone());
            }
            match arg(a, 0) {
                Value::Undefined | Value::Null => Ok(Value::Object(i.object())),
                v => Ok(Value::Object(i.to_object(&v)?)),
            }
        },
        &proto,
    );
    method(interp, &ctor, "keys", 1, |i, _, a| {
        let o = i.to_object(&arg(a, 0))?;
        let keys = enumerable_keys(i, &o)?;
        Ok(i.array(keys.iter().map(PropKey::to_value).collect()))
    });
    method(interp, &ctor, "values", 1, |i, _, a| {
        let o = i.to_object(&arg(a, 0))?;
        let keys = enumerable_keys(i, &o)?;
        let target = Value::Object(o.clone());
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            out.push(i.get_key(&target, &k)?);
        }
        Ok(i.array(out))
    });
    method(interp, &ctor, "entries", 1, |i, _, a| {
        let o = i.to_object(&arg(a, 0))?;
        let keys = enumerable_keys(i, &o)?;
        let target = Value::Object(o.clone());
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            let v = i.get_key(&target, &k)?;
            out.push(i.array(vec![k.to_value(), v]));
        }
        Ok(i.array(out))
    });
    method(interp, &ctor, "fromEntries", 1, |i, _, a| {
        let o = i.object();
        for entry in i.iterate(&arg(a, 0))? {
            if !entry.is_object() {
                let what = i.display(&entry);
                return i.type_error(format!("Iterator value {what} is not an entry object"));
            }
            let k = i.get_key(&entry, &PropKey::Index(0))?;
            let v = i.get_key(&entry, &PropKey::Index(1))?;
            let key = i.to_property_key(&k)?;
            i.create_data_property(&o, key, v)?;
        }
        Ok(Value::Object(o))
    });
    method(interp, &ctor, "assign", 2, |i, _, a| {
        let target = i.to_object(&arg(a, 0))?;
        for source in a.iter().skip(1) {
            if source.is_nullish() {
                continue;
            }
            let from = i.to_object(source)?;
            let keys = i.own_keys(&from)?;
            for k in keys {
                if let Some(d) = i.get_own_property(&from, &k)?
                    && d.enumerable == Some(true)
                {
                    let v = i.get_with(&from, &k, &Value::Object(from.clone()))?;
                    i.set_key(&Value::Object(target.clone()), k, v, true)?;
                }
            }
        }
        Ok(Value::Object(target))
    });
    method(interp, &ctor, "create", 2, |i, _, a| {
        let proto = match arg(a, 0) {
            Value::Object(o) => Some(o),
            Value::Null => None,
            other => {
                let what = i.display(&other);
                return i.type_error(format!("Object prototype may only be an Object or null: {what}"));
            }
        };
        let o = Obj::new(proto, Kind::Plain);
        i.gc_track(&o);
        if let props @ Value::Object(_) = arg(a, 1) {
            define_properties(i, &o, &props)?;
        }
        Ok(Value::Object(o))
    });
    method(interp, &ctor, "getPrototypeOf", 1, |i, _, a| {
        let o = i.to_object(&arg(a, 0))?;
        Ok(i.get_prototype_of(&o)?.map_or(Value::Null, Value::Object))
    });
    method(interp, &ctor, "setPrototypeOf", 2, |i, _, a| {
        let target = arg(a, 0);
        if target.is_nullish() {
            return i.type_error("Object.setPrototypeOf called on null or undefined");
        }
        let proto = match arg(a, 1) {
            Value::Object(o) => Some(o),
            Value::Null => None,
            other => {
                let what = i.display(&other);
                return i.type_error(format!("Object prototype may only be an Object or null: {what}"));
            }
        };
        if let Value::Object(o) = &target
            && !i.set_prototype_of(o, proto)?
        {
            return i.type_error("Cyclic __proto__ value, or the object is not extensible");
        }
        Ok(target)
    });
    method(interp, &ctor, "defineProperty", 3, |i, _, a| {
        let Value::Object(o) = arg(a, 0) else { return i.type_error("Object.defineProperty called on non-object") };
        let key = i.to_property_key(&arg(a, 1))?;
        let d = to_descriptor(i, &arg(a, 2))?;
        if !i.define_own_property(&o, key.clone(), d)? {
            return i.type_error(format!("Cannot redefine property: {}", key.display()));
        }
        Ok(Value::Object(o))
    });
    method(interp, &ctor, "defineProperties", 2, |i, _, a| {
        let Value::Object(o) = arg(a, 0) else { return i.type_error("Object.defineProperties called on non-object") };
        define_properties(i, &o, &arg(a, 1))?;
        Ok(Value::Object(o))
    });
    method(interp, &ctor, "getOwnPropertyNames", 1, |i, _, a| {
        let o = i.to_object(&arg(a, 0))?;
        let keys = i.own_keys(&o)?;
        Ok(i.array(keys.iter().filter(|k| !k.is_symbol()).map(PropKey::to_value).collect()))
    });
    method(interp, &ctor, "getOwnPropertySymbols", 1, |i, _, a| {
        let o = i.to_object(&arg(a, 0))?;
        let keys = i.own_keys(&o)?;
        Ok(i.array(keys.iter().filter(|k| k.is_symbol()).map(PropKey::to_value).collect()))
    });
    method(interp, &ctor, "getOwnPropertyDescriptor", 2, |i, _, a| {
        let o = i.to_object(&arg(a, 0))?;
        let key = i.to_property_key(&arg(a, 1))?;
        match i.get_own_property(&o, &key)? {
            Some(d) => Ok(from_descriptor(i, &d)),
            None => Ok(Value::Undefined),
        }
    });
    method(interp, &ctor, "getOwnPropertyDescriptors", 1, |i, _, a| {
        let o = i.to_object(&arg(a, 0))?;
        let out = i.object();
        for k in i.own_keys(&o)? {
            if let Some(d) = i.get_own_property(&o, &k)? {
                let v = from_descriptor(i, &d);
                i.create_data_property(&out, k, v)?;
            }
        }
        Ok(Value::Object(out))
    });
    method(interp, &ctor, "freeze", 1, |i, _, a| {
        if let Value::Object(o) = arg(a, 0) {
            integrity(i, &o, true)?;
        }
        Ok(arg(a, 0))
    });
    method(interp, &ctor, "seal", 1, |i, _, a| {
        if let Value::Object(o) = arg(a, 0) {
            integrity(i, &o, false)?;
        }
        Ok(arg(a, 0))
    });
    method(interp, &ctor, "preventExtensions", 1, |i, _, a| {
        if let Value::Object(o) = arg(a, 0)
            && !i.prevent_extensions(&o)?
        {
            return i.type_error("Cannot prevent extensions");
        }
        Ok(arg(a, 0))
    });
    method(interp, &ctor, "isFrozen", 1, |i, _, a| match arg(a, 0) {
        Value::Object(o) => Ok(Value::Bool(test_integrity(i, &o, true)?)),
        _ => Ok(Value::Bool(true)),
    });
    method(interp, &ctor, "isSealed", 1, |i, _, a| match arg(a, 0) {
        Value::Object(o) => Ok(Value::Bool(test_integrity(i, &o, false)?)),
        _ => Ok(Value::Bool(true)),
    });
    method(interp, &ctor, "isExtensible", 1, |i, _, a| match arg(a, 0) {
        Value::Object(o) => Ok(Value::Bool(i.is_extensible(&o)?)),
        _ => Ok(Value::Bool(false)),
    });
    method(interp, &ctor, "is", 2, |_, _, a| Ok(Value::Bool(crate::interp::same_value(&arg(a, 0), &arg(a, 1)))));
    method(interp, &ctor, "hasOwn", 2, |i, _, a| {
        let o = i.to_object(&arg(a, 0))?;
        let key = i.to_property_key(&arg(a, 1))?;
        Ok(Value::Bool(i.has_own(&o, &key)?))
    });
    method(interp, &ctor, "groupBy", 2, |i, _, a| {
        let items = i.iterate(&arg(a, 0))?;
        let f = arg(a, 1);
        let out = Obj::new(None, Kind::Plain);
        for (k, item) in items.into_iter().enumerate() {
            let key = i.call(&f, Value::Undefined, vec![item.clone(), Value::Number(k as f64)])?;
            let key = i.to_property_key(&key)?;
            let existing = i.get_key(&Value::Object(out.clone()), &key)?;
            match existing {
                Value::Object(arr) => {
                    if let Kind::Array(list) = &mut arr.borrow_mut().kind {
                        list.push(item);
                    }
                }
                _ => {
                    let arr = i.array(vec![item]);
                    i.create_data_property(&out, key, arr)?;
                }
            }
        }
        Ok(Value::Object(out))
    });

    // Object.prototype.
    method(interp, &proto, "hasOwnProperty", 1, |i, this, a| {
        let key = i.to_property_key(&arg(a, 0))?;
        let o = i.to_object(this)?;
        Ok(Value::Bool(i.has_own(&o, &key)?))
    });
    method(interp, &proto, "isPrototypeOf", 1, |i, this, a| {
        let Value::Object(v) = arg(a, 0) else { return Ok(Value::Bool(false)) };
        let o = i.to_object(this)?;
        let mut p = i.get_prototype_of(&v)?;
        while let Some(q) = p {
            if q.same(&o) {
                return Ok(Value::Bool(true));
            }
            p = i.get_prototype_of(&q)?;
        }
        Ok(Value::Bool(false))
    });
    method(interp, &proto, "propertyIsEnumerable", 1, |i, this, a| {
        let key = i.to_property_key(&arg(a, 0))?;
        let o = i.to_object(this)?;
        Ok(Value::Bool(matches!(i.get_own_property(&o, &key)?, Some(d) if d.enumerable == Some(true))))
    });
    let to_string = method(interp, &proto, "toString", 0, |i, this, _| Ok(Value::string(to_string_tag(i, this)?)));
    interp.intrinsics.object_to_string = to_string;
    method(interp, &proto, "toLocaleString", 0, |i, this, _| i.invoke(this, "toString", Vec::new()));
    method(interp, &proto, "valueOf", 0, |i, this, _| Ok(Value::Object(i.to_object(this)?)));
    method(interp, &proto, "__defineGetter__", 2, |i, this, a| {
        let o = i.to_object(this)?;
        let key = i.to_property_key(&arg(a, 0))?;
        let d = PropDesc { get: Some(arg(a, 1)), enumerable: Some(true), configurable: Some(true), ..Default::default() };
        i.define_own_property(&o, key, d)?;
        Ok(Value::Undefined)
    });
    method(interp, &proto, "__defineSetter__", 2, |i, this, a| {
        let o = i.to_object(this)?;
        let key = i.to_property_key(&arg(a, 0))?;
        let d = PropDesc { set: Some(arg(a, 1)), enumerable: Some(true), configurable: Some(true), ..Default::default() };
        i.define_own_property(&o, key, d)?;
        Ok(Value::Undefined)
    });
    method(interp, &proto, "__lookupGetter__", 1, |i, this, a| {
        let key = i.to_property_key(&arg(a, 0))?;
        let mut o = Some(i.to_object(this)?);
        while let Some(obj) = o {
            if let Some(d) = i.get_own_property(&obj, &key)? {
                return Ok(d.get.unwrap_or(Value::Undefined));
            }
            o = i.get_prototype_of(&obj)?;
        }
        Ok(Value::Undefined)
    });
    method(interp, &proto, "__lookupSetter__", 1, |i, this, a| {
        let key = i.to_property_key(&arg(a, 0))?;
        let mut o = Some(i.to_object(this)?);
        while let Some(obj) = o {
            if let Some(d) = i.get_own_property(&obj, &key)? {
                return Ok(d.set.unwrap_or(Value::Undefined));
            }
            o = i.get_prototype_of(&obj)?;
        }
        Ok(Value::Undefined)
    });
    let get_proto = interp.native("get __proto__", 0, |i, this, _| {
        let o = i.to_object(this)?;
        Ok(i.get_prototype_of(&o)?.map_or(Value::Null, Value::Object))
    });
    let set_proto = interp.native("set __proto__", 1, |i, this, a| {
        let proto = match arg(a, 0) {
            Value::Object(o) => Some(o),
            Value::Null => None,
            _ => return Ok(Value::Undefined),
        };
        if let Value::Object(o) = this
            && !i.set_prototype_of(o, proto)?
        {
            return i.type_error("Cyclic __proto__ value");
        }
        Ok(Value::Undefined)
    });
    interp.define_accessor_key(&proto, PropKey::Str(JsStr::new("__proto__")), Some(Value::Object(get_proto)), Some(Value::Object(set_proto)), false);
}

impl Interp {
    /// The Object constructor.
    pub(crate) fn intrinsics_object_ctor(&self) -> Obj {
        match self.protos.object.borrow().props.find_str("constructor") {
            Some((slot, _)) => match self.protos.object.borrow().props.value(slot) {
                Value::Object(o) => o.clone(),
                _ => self.protos.object.clone(),
            },
            None => self.protos.object.clone(),
        }
    }
}
