//! The language's built-in objects: Object, Function, Array, String,
//! Number, Boolean, the errors, Math, JSON, console, Map, Set, Date and the
//! global functions; and how a console shows values.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::interp::{Interp, Thrown, length16, same_value_zero, slice16, strict_equals, truthy};
use crate::number;
use crate::value::*;

const ERRORS: [&str; 7] = ["Error", "TypeError", "RangeError", "SyntaxError", "ReferenceError", "EvalError", "URIError"];

fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Undefined)
}

fn method(interp: &Interp, target: &Obj, name: &str, length: usize, f: Native) {
    target.define(name, Value::Object(interp.native(name, length, f)), false);
}

fn getter(interp: &Interp, target: &Obj, name: &str, f: Native) {
    let function = Value::Object(interp.native(name, 0, f));
    interp.define_accessor(target, name, Some(function), None, false);
}

fn constructor(interp: &Interp, name: &str, length: usize, f: Native, prototype: &Obj) -> Obj {
    let function = interp.native(name, length, f);
    function.define("prototype", Value::Object(prototype.clone()), false);
    prototype.define("constructor", Value::Object(function.clone()), false);
    interp.global.define(name, Value::Object(function.clone()), false);
    function
}

fn constant(target: &Obj, name: &str, value: Value) {
    target.define(name, value, false);
    if let Some((_, Slot::Data { writable, .. })) = target.borrow_mut().props.iter_mut().find(|(k, _)| &**k == name) {
        *writable = false;
    }
}

/// An index argument: negative counts from the end; clamped to `0..=length`.
fn relative(interp: &mut Interp, value: &Value, length: usize, default: usize) -> Thrown<usize> {
    if matches!(value, Value::Undefined) {
        return Ok(default);
    }
    let n = libm::trunc(interp.to_number(value)?);
    let n = if n.is_nan() { 0.0 } else { n };
    Ok(if n < 0.0 { (length as f64 + n).max(0.0) as usize } else { n.min(length as f64) as usize })
}

fn this_items(interp: &Interp, this: &Value) -> Thrown<Obj> {
    match this {
        Value::Object(o) if matches!(o.borrow().kind, Kind::Array(_)) => Ok(o.clone()),
        _ => interp.throw("TypeError", "an array method was used on something that isn't an array"),
    }
}

fn items(this: &Obj) -> Vec<Value> {
    match &this.borrow().kind {
        Kind::Array(items) => items.clone(),
        _ => Vec::new(),
    }
}

fn set_items(this: &Obj, values: Vec<Value>) {
    if let Kind::Array(items) = &mut this.borrow_mut().kind {
        *items = values;
    }
}

fn this_string(interp: &mut Interp, this: &Value) -> Thrown<Rc<str>> {
    match this {
        Value::String(s) => Ok(s.clone()),
        Value::Undefined | Value::Null => interp.throw("TypeError", "a string method was used on null or undefined"),
        Value::Object(o) if matches!(&o.borrow().kind, Kind::Boxed(Value::String(_))) => match &o.borrow().kind {
            Kind::Boxed(Value::String(s)) => Ok(s.clone()),
            _ => unreachable!(),
        },
        other => interp.to_string(other),
    }
}

fn this_number(interp: &mut Interp, this: &Value) -> Thrown<f64> {
    match this {
        Value::Number(n) => Ok(*n),
        Value::Object(o) if matches!(&o.borrow().kind, Kind::Boxed(Value::Number(_))) => match &o.borrow().kind {
            Kind::Boxed(Value::Number(n)) => Ok(*n),
            _ => unreachable!(),
        },
        _ => interp.throw("TypeError", "a number method was used on something that isn't a number"),
    }
}

fn units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

fn find_units(haystack: &[u16], needle: &[u16], from: usize) -> Option<usize> {
    if needle.is_empty() {
        return (from <= haystack.len()).then_some(from);
    }
    (from..=haystack.len().saturating_sub(needle.len())).find(|&i| haystack[i..].starts_with(needle))
}

pub fn install(interp: &mut Interp) {
    let global = interp.global.clone();
    let p = (
        interp.protos.object.clone(),
        interp.protos.function.clone(),
        interp.protos.array.clone(),
        interp.protos.string.clone(),
        interp.protos.number.clone(),
        interp.protos.boolean.clone(),
        interp.protos.error.clone(),
    );
    let (object_proto, function_proto, array_proto, string_proto, number_proto, boolean_proto, error_proto) = p;

    // Globals.
    constant(&global, "undefined", Value::Undefined);
    constant(&global, "NaN", Value::Number(f64::NAN));
    constant(&global, "Infinity", Value::Number(f64::INFINITY));
    global.define("globalThis", Value::Object(global.clone()), false);
    method(interp, &global, "parseInt", 2, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        let radix = i.to_number(&arg(a, 1))?;
        Ok(Value::Number(number::parse_int(&text, if radix.is_nan() { 0 } else { radix as u32 })))
    });
    method(interp, &global, "parseFloat", 1, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        Ok(Value::Number(number::parse_float(&text)))
    });
    method(interp, &global, "isNaN", 1, |i, _, a| Ok(Value::Bool(i.to_number(&arg(a, 0))?.is_nan())));
    method(interp, &global, "isFinite", 1, |i, _, a| Ok(Value::Bool(i.to_number(&arg(a, 0))?.is_finite())));
    method(interp, &global, "encodeURIComponent", 1, |i, _, a| Ok(Value::string(encode_uri(&i.to_string(&arg(a, 0))?, "-_.!~*'()"))));
    method(interp, &global, "encodeURI", 1, |i, _, a| Ok(Value::string(encode_uri(&i.to_string(&arg(a, 0))?, "-_.!~*'();/?:@&=+$,#"))));
    method(interp, &global, "decodeURIComponent", 1, |i, _, a| decode_uri(i, &arg(a, 0)));
    method(interp, &global, "decodeURI", 1, |i, _, a| decode_uri(i, &arg(a, 0)));

    // Object.
    let object = constructor(interp, "Object", 1, |i, this, a| {
        let value = arg(a, 0);
        Ok(match value {
            Value::Object(_) => value,
            Value::Undefined | Value::Null => match this {
                Value::Object(o) if !o.same(&i.global) => this.clone(),
                _ => Value::Object(i.object()),
            },
            primitive => box_primitive(i, primitive),
        })
    }, &object_proto);
    method(interp, &object, "keys", 1, |i, _, a| {
        let keys = i.keys(&arg(a, 0), false).into_iter().map(Value::String).collect();
        Ok(i.array(keys))
    });
    method(interp, &object, "values", 1, |i, _, a| {
        let target = arg(a, 0);
        let mut values = Vec::new();
        for key in i.keys(&target, false) {
            values.push(i.get(&target, &key)?);
        }
        Ok(i.array(values))
    });
    method(interp, &object, "entries", 1, |i, _, a| {
        let target = arg(a, 0);
        let mut entries = Vec::new();
        for key in i.keys(&target, false) {
            let value = i.get(&target, &key)?;
            entries.push(i.array(vec![Value::String(key), value]));
        }
        Ok(i.array(entries))
    });
    method(interp, &object, "assign", 2, |i, _, a| {
        let target = arg(a, 0);
        for source in a.iter().skip(1) {
            for key in i.keys(source, false) {
                let value = i.get(source, &key)?;
                i.put(&target, &key, value)?;
            }
        }
        Ok(target)
    });
    method(interp, &object, "create", 2, |i, _, a| {
        let proto = match arg(a, 0) {
            Value::Object(o) => Some(o),
            Value::Null => None,
            _ => return i.throw("TypeError", "Object prototype may only be an Object or null"),
        };
        let created = Obj::new(proto, Kind::Plain);
        if let Value::Object(_) = arg(a, 1) {
            define_properties(i, &created, &arg(a, 1))?;
        }
        Ok(Value::Object(created))
    });
    method(interp, &object, "freeze", 1, |_, _, a| {
        if let Value::Object(o) = arg(a, 0) {
            o.borrow_mut().frozen = true;
        }
        Ok(arg(a, 0))
    });
    method(interp, &object, "isFrozen", 1, |_, _, a| Ok(Value::Bool(arg(a, 0).as_object().is_none_or(|o| o.borrow().frozen))));
    method(interp, &object, "seal", 1, |_, _, a| Ok(arg(a, 0)));
    method(interp, &object, "preventExtensions", 1, |_, _, a| Ok(arg(a, 0)));
    method(interp, &object, "getPrototypeOf", 1, |i, _, a| {
        Ok(match arg(a, 0) {
            Value::Object(o) => o.proto().map_or(Value::Null, Value::Object),
            Value::String(_) => Value::Object(i.protos.string.clone()),
            Value::Number(_) => Value::Object(i.protos.number.clone()),
            Value::Bool(_) => Value::Object(i.protos.boolean.clone()),
            _ => return i.throw("TypeError", "Cannot convert undefined or null to object"),
        })
    });
    method(interp, &object, "setPrototypeOf", 2, |_, _, a| {
        if let Value::Object(o) = arg(a, 0) {
            o.borrow_mut().proto = arg(a, 1).as_object().cloned();
        }
        Ok(arg(a, 0))
    });
    method(interp, &object, "defineProperty", 3, |i, _, a| {
        let Value::Object(target) = arg(a, 0) else { return i.throw("TypeError", "Object.defineProperty called on non-object") };
        let key = i.to_key(&arg(a, 1))?;
        define_property(i, &target, &key, &arg(a, 2))?;
        Ok(arg(a, 0))
    });
    method(interp, &object, "defineProperties", 2, |i, _, a| {
        let Value::Object(target) = arg(a, 0) else { return i.throw("TypeError", "Object.defineProperties called on non-object") };
        define_properties(i, &target, &arg(a, 1))?;
        Ok(arg(a, 0))
    });
    method(interp, &object, "getOwnPropertyNames", 1, |i, _, a| {
        let target = arg(a, 0);
        let mut names: Vec<Value> = i.keys(&target, false).into_iter().map(Value::String).collect();
        if let Value::Object(o) = &target {
            for (key, _) in &o.borrow().props {
                if !names.iter().any(|n| matches!(n, Value::String(s) if s == key)) {
                    names.push(Value::String(key.clone()));
                }
            }
            if matches!(o.borrow().kind, Kind::Array(_)) {
                names.push(Value::str("length"));
            }
        }
        Ok(i.array(names))
    });
    method(interp, &object, "getOwnPropertyDescriptor", 2, |i, _, a| {
        let target = arg(a, 0);
        let key = i.to_key(&arg(a, 1))?;
        if !has_own(&target, &key) {
            return Ok(Value::Undefined);
        }
        let slot = target.as_object().and_then(|o| {
            o.borrow().own(&key).map(|slot| match slot {
                Slot::Data { value, enumerable, writable } => (Some(value.clone()), None, None, *enumerable, *writable),
                Slot::Accessor { get, set, enumerable } => (None, get.clone(), set.clone(), *enumerable, true),
            })
        });
        let descriptor = i.object();
        match slot {
            Some((Some(value), _, _, enumerable, writable)) => {
                descriptor.define("value", value, true);
                descriptor.define("writable", Value::Bool(writable), true);
                descriptor.define("enumerable", Value::Bool(enumerable), true);
            }
            Some((None, get, set, enumerable, _)) => {
                descriptor.define("get", get.unwrap_or(Value::Undefined), true);
                descriptor.define("set", set.unwrap_or(Value::Undefined), true);
                descriptor.define("enumerable", Value::Bool(enumerable), true);
            }
            // An array's element or length, or a string's character.
            None => {
                let value = i.get(&target, &key)?;
                descriptor.define("value", value, true);
                descriptor.define("writable", Value::Bool(true), true);
                descriptor.define("enumerable", Value::Bool(&*key != "length"), true);
            }
        }
        descriptor.define("configurable", Value::Bool(true), true);
        Ok(Value::Object(descriptor))
    });
    method(interp, &object, "fromEntries", 1, |i, _, a| {
        let created = i.object();
        for entry in i.iterate(&arg(a, 0))? {
            let key = i.get(&entry, "0")?;
            let key = i.to_key(&key)?;
            let value = i.get(&entry, "1")?;
            created.define(&key, value, true);
        }
        Ok(Value::Object(created))
    });
    method(interp, &object, "is", 2, |_, _, a| {
        let (x, y) = (arg(a, 0), arg(a, 1));
        Ok(Value::Bool(match (&x, &y) {
            (Value::Number(m), Value::Number(n)) if *m == 0.0 && *n == 0.0 => m.is_sign_negative() == n.is_sign_negative(),
            _ => same_value_zero(&x, &y),
        }))
    });
    method(interp, &object_proto, "hasOwnProperty", 1, |i, this, a| {
        let key = i.to_key(&arg(a, 0))?;
        Ok(Value::Bool(has_own(this, &key)))
    });
    method(interp, &object_proto, "propertyIsEnumerable", 1, |i, this, a| {
        let key = i.to_key(&arg(a, 0))?;
        Ok(Value::Bool(i.keys(this, false).contains(&key)))
    });
    method(interp, &object_proto, "isPrototypeOf", 1, |_, this, a| {
        let Value::Object(me) = this else { return Ok(Value::Bool(false)) };
        let mut current = arg(a, 0).as_object().and_then(Obj::proto);
        while let Some(o) = current {
            if o.same(me) {
                return Ok(Value::Bool(true));
            }
            current = o.proto();
        }
        Ok(Value::Bool(false))
    });
    method(interp, &object_proto, "toString", 0, |_, this, _| {
        let kind = match this {
            Value::Undefined => "Undefined",
            Value::Null => "Null",
            Value::Bool(_) => "Boolean",
            Value::Number(_) => "Number",
            Value::String(_) => "String",
            Value::Object(o) => match &o.borrow().kind {
                Kind::Array(_) => "Array",
                Kind::Function(_) => "Function",
                Kind::Error => "Error",
                Kind::Date(_) => "Date",
                Kind::RegExp(_) => "RegExp",
                Kind::Promise(_) => "Promise",
                Kind::Host(_) => "HTMLElement",
                Kind::Boxed(Value::String(_)) => "String",
                Kind::Boxed(Value::Number(_)) => "Number",
                Kind::Boxed(_) => "Boolean",
                _ => "Object",
            },
        };
        Ok(Value::string(format!("[object {kind}]")))
    });
    method(interp, &object_proto, "toLocaleString", 0, |i, this, _| {
        let f = i.get(this, "toString")?;
        i.call(&f, this.clone(), Vec::new())
    });
    method(interp, &object_proto, "valueOf", 0, |_, this, _| Ok(this.clone()));

    // Function.
    let function = constructor(interp, "Function", 1, |i, _, _| i.throw("EvalError", "making functions from text isn't supported"), &function_proto);
    let _ = function;
    method(interp, &function_proto, "call", 1, |i, this, a| i.call(this, arg(a, 0), a.get(1..).map(<[Value]>::to_vec).unwrap_or_default()));
    method(interp, &function_proto, "apply", 2, |i, this, a| {
        let args = match arg(a, 1) {
            Value::Undefined | Value::Null => Vec::new(),
            list => array_like(i, &list)?,
        };
        i.call(this, arg(a, 0), args)
    });
    method(interp, &function_proto, "bind", 1, |i, this, a| {
        let Value::Object(target) = this else { return i.throw("TypeError", "Bind must be called on a function") };
        let bound = Obj::new(Some(i.protos.function.clone()), Kind::Function(Func::Bound { target: target.clone(), this: arg(a, 0), args: a.get(1..).map(<[Value]>::to_vec).unwrap_or_default() }));
        let name = i.get(this, "name")?;
        let name = i.to_string(&name)?;
        bound.define("name", Value::string(format!("bound {name}")), false);
        Ok(Value::Object(bound))
    });
    method(interp, &function_proto, "toString", 0, |i, this, _| {
        let name = i.get(this, "name")?;
        let name = i.to_string(&name)?;
        Ok(Value::string(format!("function {name}() {{ [code] }}")))
    });

    install_array(interp, &array_proto);
    install_string(interp, &string_proto);

    // Number and Boolean.
    let number_constructor = constructor(interp, "Number", 1, |i, this, a| {
        let n = if a.is_empty() { 0.0 } else { i.to_number(&a[0])? };
        Ok(into_box(this, Value::Number(n), &i.protos.number))
    }, &number_proto);
    for (name, value) in [
        ("MAX_SAFE_INTEGER", 9_007_199_254_740_991.0),
        ("MIN_SAFE_INTEGER", -9_007_199_254_740_991.0),
        ("EPSILON", f64::EPSILON),
        ("MAX_VALUE", f64::MAX),
        ("MIN_VALUE", 5e-324),
        ("POSITIVE_INFINITY", f64::INFINITY),
        ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
        ("NaN", f64::NAN),
    ] {
        constant(&number_constructor, name, Value::Number(value));
    }
    method(interp, &number_constructor, "isInteger", 1, |_, _, a| Ok(Value::Bool(matches!(arg(a, 0), Value::Number(n) if n.is_finite() && libm::trunc(n) == n))));
    method(interp, &number_constructor, "isSafeInteger", 1, |_, _, a| Ok(Value::Bool(matches!(arg(a, 0), Value::Number(n) if libm::trunc(n) == n && n.abs() <= 9_007_199_254_740_991.0))));
    method(interp, &number_constructor, "isFinite", 1, |_, _, a| Ok(Value::Bool(matches!(arg(a, 0), Value::Number(n) if n.is_finite()))));
    method(interp, &number_constructor, "isNaN", 1, |_, _, a| Ok(Value::Bool(matches!(arg(a, 0), Value::Number(n) if n.is_nan()))));
    let parse_float = global.borrow().own("parseFloat").map(|s| match s {
        Slot::Data { value, .. } => value.clone(),
        _ => Value::Undefined,
    });
    let parse_int = global.borrow().own("parseInt").map(|s| match s {
        Slot::Data { value, .. } => value.clone(),
        _ => Value::Undefined,
    });
    number_constructor.define("parseFloat", parse_float.unwrap_or(Value::Undefined), false);
    number_constructor.define("parseInt", parse_int.unwrap_or(Value::Undefined), false);
    method(interp, &number_proto, "toString", 1, |i, this, a| {
        let n = this_number(i, this)?;
        let radix = match arg(a, 0) {
            Value::Undefined => 10,
            r => i.to_number(&r)? as u32,
        };
        if !(2..=36).contains(&radix) {
            return i.throw("RangeError", "toString() radix must be between 2 and 36");
        }
        Ok(Value::string(number::to_radix(n, radix)))
    });
    method(interp, &number_proto, "toFixed", 1, |i, this, a| {
        let n = this_number(i, this)?;
        let digits = i.to_number(&arg(a, 0))?;
        let digits = if digits.is_nan() { 0 } else { digits as usize };
        if digits > 100 {
            return i.throw("RangeError", "toFixed() digits argument must be between 0 and 100");
        }
        if !n.is_finite() || n.abs() >= 1e21 {
            return Ok(Value::string(number::to_string(n)));
        }
        // Halves round away from zero, as JavaScript does.
        let scale = libm::pow(10.0, digits as f64);
        let rounded = libm::round(n * scale) / scale;
        Ok(Value::string(format!("{rounded:.digits$}")))
    });
    method(interp, &number_proto, "toPrecision", 1, |i, this, a| {
        let n = this_number(i, this)?;
        if matches!(arg(a, 0), Value::Undefined) || !n.is_finite() || n == 0.0 {
            return Ok(Value::string(number::to_string(n)));
        }
        let precision = i.to_number(&arg(a, 0))?.clamp(1.0, 100.0) as i32;
        let magnitude = libm::floor(libm::log10(n.abs())) as i32;
        let decimals = (precision - 1 - magnitude).max(0) as usize;
        Ok(Value::string(format!("{n:.decimals$}")))
    });
    method(interp, &number_proto, "valueOf", 0, |i, this, _| Ok(Value::Number(this_number(i, this)?)));
    method(interp, &number_proto, "toLocaleString", 0, |i, this, _| {
        let n = this_number(i, this)?;
        Ok(Value::string(group_thousands(&number::to_string(libm::round(n * 1000.0) / 1000.0))))
    });
    constructor(interp, "Boolean", 1, |_, this, a| Ok(into_box(this, Value::Bool(truthy(&arg(a, 0))), &Obj::new(None, Kind::Plain))), &boolean_proto);
    method(interp, &boolean_proto, "toString", 0, |_, this, _| Ok(Value::str(if boolean_value(this) { "true" } else { "false" })));
    method(interp, &boolean_proto, "valueOf", 0, |_, this, _| Ok(Value::Bool(boolean_value(this))));

    // Errors.
    error_proto.define("name", Value::str("Error"), false);
    error_proto.define("message", Value::str(""), false);
    method(interp, &error_proto, "toString", 0, |i, this, _| {
        let name = i.get(this, "name")?;
        let name = i.to_string(&name)?;
        let message = i.get(this, "message")?;
        let message = i.to_string(&message)?;
        Ok(Value::string(if message.is_empty() { name.to_string() } else { format!("{name}: {message}") }))
    });
    let error_natives: [Native; 7] = [
        |i, t, a| make_error(i, t, a, "Error"),
        |i, t, a| make_error(i, t, a, "TypeError"),
        |i, t, a| make_error(i, t, a, "RangeError"),
        |i, t, a| make_error(i, t, a, "SyntaxError"),
        |i, t, a| make_error(i, t, a, "ReferenceError"),
        |i, t, a| make_error(i, t, a, "EvalError"),
        |i, t, a| make_error(i, t, a, "URIError"),
    ];
    let mut error_constructor = None;
    for (name, native) in ERRORS.iter().zip(error_natives) {
        let proto = if *name == "Error" { error_proto.clone() } else { Obj::new(Some(error_proto.clone()), Kind::Plain) };
        proto.define("name", Value::str(name), false);
        let c = constructor(interp, name, 1, native, &proto);
        if *name == "Error" {
            error_constructor = Some(c);
        } else if let Some(parent) = &error_constructor {
            c.borrow_mut().proto = Some(parent.clone());
        }
        interp.error_protos.push((name, proto));
    }

    install_regexp(interp, &string_proto);
    install_math(interp);
    install_json(interp);
    install_collections(interp);
    install_date(interp);

    // console.
    let console = interp.object();
    for name in ["log", "info", "warn", "error", "debug", "trace"] {
        method(interp, &console, name, 0, |i, _, a| {
            let mut line = String::new();
            for (n, value) in a.iter().enumerate() {
                if n > 0 {
                    line.push(' ');
                }
                match value {
                    Value::String(s) => line.push_str(s),
                    other => line.push_str(&inspect(i, other, 0)),
                }
            }
            (i.print)(&line);
            Ok(Value::Undefined)
        });
    }
    global.define("console", Value::Object(console), false);

    // Symbol, as far as iterators need it: Symbol.iterator is a key.
    let symbol = interp.native("Symbol", 0, |i, _, a| {
        let description = match arg(a, 0) {
            Value::Undefined => Rc::from(""),
            d => i.to_string(&d)?,
        };
        i.random = i.random.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        Ok(Value::string(format!("@@{description}#{:x}", i.random >> 40)))
    });
    symbol.define("iterator", Value::str("@@iterator"), false);
    symbol.define("asyncIterator", Value::str("@@asyncIterator"), false);
    symbol.define("toPrimitive", Value::str("@@toPrimitive"), false);
    symbol.define("toStringTag", Value::str("@@toStringTag"), false);
    global.define("Symbol", Value::Object(symbol), false);
}

fn has_own(this: &Value, key: &str) -> bool {
    match this {
        Value::Object(o) => {
            let b = o.borrow();
            let special = match &b.kind {
                Kind::Array(items) => key == "length" || index_of(key).is_some_and(|i| i < items.len()),
                Kind::Boxed(Value::String(s)) => key == "length" || index_of(key).is_some_and(|i| i < length16(s)),
                _ => false,
            };
            special || b.own(key).is_some()
        }
        Value::String(s) => key == "length" || index_of(key).is_some_and(|i| i < length16(s)),
        _ => false,
    }
}

fn boolean_value(this: &Value) -> bool {
    match this {
        Value::Bool(b) => *b,
        Value::Object(o) => matches!(&o.borrow().kind, Kind::Boxed(Value::Bool(true))),
        _ => false,
    }
}

fn box_primitive(interp: &Interp, value: Value) -> Value {
    let proto = match value {
        Value::String(_) => interp.protos.string.clone(),
        Value::Number(_) => interp.protos.number.clone(),
        _ => interp.protos.boolean.clone(),
    };
    Value::Object(Obj::new(Some(proto), Kind::Boxed(value)))
}

/// What a Number, String or Boolean constructor gives: the primitive when
/// called, or (with `new`, which passes the object made) that object
/// around it.
fn into_box(this: &Value, value: Value, _proto: &Obj) -> Value {
    match this {
        Value::Object(o) if matches!(o.borrow().kind, Kind::Plain) && o.borrow().props.is_empty() && o.proto().is_some() => {
            o.borrow_mut().kind = Kind::Boxed(value);
            this.clone()
        }
        _ => value,
    }
}

fn make_error(interp: &mut Interp, this: &Value, args: &[Value], kind: &str) -> Thrown<Value> {
    let message = match arg(args, 0) {
        Value::Undefined => None,
        m => Some(interp.to_string(&m)?),
    };
    // With `new` (or `super(...)`), `this` is the error being made.
    if let Value::Object(o) = this
        && !o.same(&interp.global)
        && !matches!(o.borrow().kind, Kind::Function(_))
    {
        o.borrow_mut().kind = Kind::Error;
        if let Some(message) = message {
            o.define("message", Value::String(message), false);
        }
        if let Value::Object(options) = arg(args, 1) {
            let cause = interp.get(&Value::Object(options), "cause")?;
            if !matches!(cause, Value::Undefined) {
                o.define("cause", cause, false);
            }
        }
        return Ok(this.clone());
    }
    let error = interp.error(kind, message.as_deref().unwrap_or(""));
    if message.is_none()
        && let Value::Object(o) = &error
    {
        o.borrow_mut().props.retain(|(k, _)| &**k != "message");
    }
    Ok(error)
}

fn array_like(interp: &mut Interp, value: &Value) -> Thrown<Vec<Value>> {
    if let Value::Object(o) = value
        && let Kind::Array(items) = &o.borrow().kind
    {
        return Ok(items.clone());
    }
    let length = interp.get(value, "length")?;
    let length = interp.to_number(&length)?;
    let length = if length.is_nan() { 0 } else { (length as usize).min(10_000_000) };
    let mut values = Vec::with_capacity(length);
    for index in 0..length {
        values.push(interp.get(value, &number::to_string(index as f64))?);
    }
    Ok(values)
}

fn define_property(interp: &mut Interp, target: &Obj, key: &str, descriptor: &Value) -> Thrown<()> {
    let get = interp.get(descriptor, "get")?;
    let set = interp.get(descriptor, "set")?;
    let enumerable = truthy(&interp.get(descriptor, "enumerable")?);
    if get.is_callable() || set.is_callable() {
        interp.define_accessor(target, key, get.is_callable().then_some(get), set.is_callable().then_some(set), enumerable);
        return Ok(());
    }
    let value = interp.get(descriptor, "value")?;
    let writable = truthy(&interp.get(descriptor, "writable")?);
    // (Arrays keep their elements apart.)
    if index_of(key).is_some() && matches!(target.borrow().kind, Kind::Array(_)) {
        return interp.put(&Value::Object(target.clone()), key, value);
    }
    let mut b = target.borrow_mut();
    let slot = Slot::Data { value, enumerable, writable };
    match b.props.iter_mut().find(|(k, _)| &**k == key) {
        Some((_, existing)) => *existing = slot,
        None => b.props.push((Rc::from(key), slot)),
    }
    Ok(())
}

fn define_properties(interp: &mut Interp, target: &Obj, descriptors: &Value) -> Thrown<()> {
    for key in interp.keys(descriptors, false) {
        let descriptor = interp.get(descriptors, &key)?;
        define_property(interp, target, &key, &descriptor)?;
    }
    Ok(())
}

fn group_thousands(text: &str) -> String {
    let (sign, rest) = text.strip_prefix('-').map_or(("", text), |r| ("-", r));
    let (whole, fraction) = rest.split_once('.').map_or((rest, None), |(w, f)| (w, Some(f)));
    if !whole.bytes().all(|b| b.is_ascii_digit()) {
        return String::from(text);
    }
    let mut grouped = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    match fraction {
        Some(f) => format!("{sign}{grouped}.{f}"),
        None => format!("{sign}{grouped}"),
    }
}

fn encode_uri(text: &str, keep: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() || keep.contains(c) {
            out.push(c);
        } else {
            let mut buffer = [0u8; 4];
            for byte in c.encode_utf8(&mut buffer).bytes() {
                out.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    out
}

fn decode_uri(interp: &mut Interp, value: &Value) -> Thrown<Value> {
    let text = interp.to_string(value)?;
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' {
            let hex = text.get(at + 1..at + 3).and_then(|h| u8::from_str_radix(h, 16).ok());
            match hex {
                Some(byte) => {
                    out.push(byte);
                    at += 3;
                    continue;
                }
                None => return interp.throw("URIError", "URI malformed"),
            }
        }
        out.push(bytes[at]);
        at += 1;
    }
    match String::from_utf8(out) {
        Ok(decoded) => Ok(Value::string(decoded)),
        Err(_) => interp.throw("URIError", "URI malformed"),
    }
}

/// Calls `callback(item, index, array)` for each item of `this` array.
fn each(interp: &mut Interp, this: &Value, args: &[Value], mut visit: impl FnMut(&mut Interp, usize, &Value, Value) -> Thrown<bool>) -> Thrown<()> {
    let array = this_items(interp, this)?;
    let callback = arg(args, 0);
    if !callback.is_callable() {
        return interp.throw("TypeError", "the callback is not a function");
    }
    let this_arg = arg(args, 1);
    let mut index = 0;
    loop {
        let item = match &array.borrow().kind {
            Kind::Array(items) if index < items.len() => items[index].clone(),
            _ => break,
        };
        let result = interp.call(&callback, this_arg.clone(), vec![item.clone(), Value::Number(index as f64), this.clone()])?;
        if !visit(interp, index, &item, result)? {
            break;
        }
        index += 1;
    }
    Ok(())
}

/// A stable merge sort that can stop on an error from the comparison.
fn sort(interp: &mut Interp, values: Vec<Value>, compare: &Value) -> Thrown<Vec<Value>> {
    if values.len() <= 1 {
        return Ok(values);
    }
    let mut right = values;
    let left: Vec<Value> = right.drain(..right.len() / 2).collect();
    let (left, right) = (sort(interp, left, compare)?, sort(interp, right, compare)?);
    let mut merged = Vec::with_capacity(left.len() + right.len());
    let (mut l, mut r) = (left.into_iter().peekable(), right.into_iter().peekable());
    while let (Some(a), Some(b)) = (l.peek(), r.peek()) {
        let take_right = match (a, b) {
            (Value::Undefined, _) => !matches!(b, Value::Undefined),
            (_, Value::Undefined) => false,
            _ if compare.is_callable() => {
                let order = interp.call(compare, Value::Undefined, vec![a.clone(), b.clone()])?;
                interp.to_number(&order)? > 0.0
            }
            _ => {
                let (x, y) = (interp.to_string(a)?, interp.to_string(b)?);
                x.encode_utf16().gt(y.encode_utf16())
            }
        };
        merged.push(if take_right { r.next().unwrap() } else { l.next().unwrap() });
    }
    merged.extend(l);
    merged.extend(r);
    Ok(merged)
}

fn flatten(interp: &mut Interp, values: Vec<Value>, depth: f64, out: &mut Vec<Value>) {
    for value in values {
        let inner = match &value {
            Value::Object(o) if depth >= 1.0 => match &o.borrow().kind {
                Kind::Array(items) => Some(items.clone()),
                _ => None,
            },
            _ => None,
        };
        match inner {
            Some(items) => flatten(interp, items, depth - 1.0, out),
            None => out.push(value),
        }
    }
}

fn install_array(interp: &mut Interp, proto: &Obj) {
    let array = constructor(interp, "Array", 1, |i, _, a| {
        Ok(match a {
            [Value::Number(n)] => {
                if *n < 0.0 || libm::trunc(*n) != *n || *n > 50_000_000.0 {
                    return i.throw("RangeError", "Invalid array length");
                }
                i.array(vec![Value::Undefined; *n as usize])
            }
            _ => i.array(a.to_vec()),
        })
    }, proto);
    method(interp, &array, "isArray", 1, |_, _, a| Ok(Value::Bool(matches!(arg(a, 0), Value::Object(o) if matches!(o.borrow().kind, Kind::Array(_))))));
    method(interp, &array, "of", 0, |i, _, a| Ok(i.array(a.to_vec())));
    method(interp, &array, "from", 1, |i, _, a| {
        let source = arg(a, 0);
        let values = match &source {
            Value::Undefined | Value::Null => return i.throw("TypeError", "Array.from needs something to make an array from"),
            Value::String(_) => i.iterate(&source)?,
            Value::Object(o) if matches!(o.borrow().kind, Kind::Array(_) | Kind::Map(_) | Kind::Set(_)) => i.iterate(&source)?,
            _ if i.get(&source, "@@iterator")?.is_callable() => i.iterate(&source)?,
            _ => array_like(i, &source)?,
        };
        let map = arg(a, 1);
        if map.is_callable() {
            let mut mapped = Vec::with_capacity(values.len());
            for (index, value) in values.into_iter().enumerate() {
                mapped.push(i.call(&map, Value::Undefined, vec![value, Value::Number(index as f64)])?);
            }
            return Ok(i.array(mapped));
        }
        Ok(i.array(values))
    });
    method(interp, proto, "push", 1, |i, this, a| {
        let array = this_items(i, this)?;
        if let Kind::Array(items) = &mut array.borrow_mut().kind {
            items.extend_from_slice(a);
            return Ok(Value::Number(items.len() as f64));
        }
        Ok(Value::Undefined)
    });
    method(interp, proto, "pop", 0, |i, this, _| {
        let array = this_items(i, this)?;
        let popped = match &mut array.borrow_mut().kind {
            Kind::Array(items) => items.pop(),
            _ => None,
        };
        Ok(popped.unwrap_or(Value::Undefined))
    });
    method(interp, proto, "shift", 0, |i, this, _| {
        let array = this_items(i, this)?;
        let shifted = match &mut array.borrow_mut().kind {
            Kind::Array(items) if !items.is_empty() => Some(items.remove(0)),
            _ => None,
        };
        Ok(shifted.unwrap_or(Value::Undefined))
    });
    method(interp, proto, "unshift", 1, |i, this, a| {
        let array = this_items(i, this)?;
        if let Kind::Array(items) = &mut array.borrow_mut().kind {
            items.splice(0..0, a.iter().cloned());
            return Ok(Value::Number(items.len() as f64));
        }
        Ok(Value::Undefined)
    });
    method(interp, proto, "slice", 2, |i, this, a| {
        let values = items(&this_items(i, this)?);
        let start = relative(i, &arg(a, 0), values.len(), 0)?;
        let end = relative(i, &arg(a, 1), values.len(), values.len())?;
        Ok(i.array(values.get(start..end.max(start)).map(<[Value]>::to_vec).unwrap_or_default()))
    });
    method(interp, proto, "splice", 2, |i, this, a| {
        let array = this_items(i, this)?;
        let mut values = items(&array);
        let start = relative(i, &arg(a, 0), values.len(), 0)?;
        let count = match a.len() {
            0 => 0,
            1 => values.len() - start,
            _ => {
                let n = i.to_number(&a[1])?;
                (if n.is_nan() { 0.0 } else { n.max(0.0) } as usize).min(values.len() - start)
            }
        };
        let removed: Vec<Value> = values.splice(start..start + count, a.iter().skip(2).cloned()).collect();
        set_items(&array, values);
        Ok(i.array(removed))
    });
    method(interp, proto, "concat", 1, |i, this, a| {
        let mut values = items(&this_items(i, this)?);
        for value in a {
            match value {
                Value::Object(o) if matches!(o.borrow().kind, Kind::Array(_)) => values.extend(items(o)),
                other => values.push(other.clone()),
            }
        }
        Ok(i.array(values))
    });
    method(interp, proto, "join", 1, |i, this, a| {
        let values = items(&this_items(i, this)?);
        let separator = match arg(a, 0) {
            Value::Undefined => Rc::from(","),
            s => i.to_string(&s)?,
        };
        let mut joined = String::new();
        for (n, value) in values.iter().enumerate() {
            if n > 0 {
                joined.push_str(&separator);
            }
            if !value.is_nullish() {
                joined.push_str(&i.to_string(value)?);
            }
        }
        Ok(Value::string(joined))
    });
    let join = proto.borrow().own("join").map(|s| match s {
        Slot::Data { value, .. } => value.clone(),
        _ => Value::Undefined,
    });
    proto.define("toString", join.unwrap_or(Value::Undefined), false);
    method(interp, proto, "reverse", 0, |i, this, _| {
        let array = this_items(i, this)?;
        if let Kind::Array(items) = &mut array.borrow_mut().kind {
            items.reverse();
        }
        Ok(this.clone())
    });
    method(interp, proto, "indexOf", 1, |i, this, a| {
        let values = items(&this_items(i, this)?);
        let from = relative(i, &arg(a, 1), values.len(), 0)?;
        let target = arg(a, 0);
        Ok(Value::Number(values.iter().enumerate().skip(from).find(|(_, v)| strict_equals(v, &target)).map_or(-1.0, |(n, _)| n as f64)))
    });
    method(interp, proto, "lastIndexOf", 1, |i, this, a| {
        let values = items(&this_items(i, this)?);
        let target = arg(a, 0);
        Ok(Value::Number(values.iter().rposition(|v| strict_equals(v, &target)).map_or(-1.0, |n| n as f64)))
    });
    method(interp, proto, "includes", 1, |i, this, a| {
        let values = items(&this_items(i, this)?);
        let target = arg(a, 0);
        Ok(Value::Bool(values.iter().any(|v| same_value_zero(v, &target))))
    });
    method(interp, proto, "map", 1, |i, this, a| {
        let mut mapped = Vec::new();
        each(i, this, a, |_, _, _, result| {
            mapped.push(result);
            Ok(true)
        })?;
        Ok(i.array(mapped))
    });
    method(interp, proto, "filter", 1, |i, this, a| {
        let mut kept = Vec::new();
        each(i, this, a, |_, _, item, result| {
            if truthy(&result) {
                kept.push(item.clone());
            }
            Ok(true)
        })?;
        Ok(i.array(kept))
    });
    method(interp, proto, "forEach", 1, |i, this, a| {
        each(i, this, a, |_, _, _, _| Ok(true))?;
        Ok(Value::Undefined)
    });
    method(interp, proto, "some", 1, |i, this, a| {
        let mut found = false;
        each(i, this, a, |_, _, _, result| {
            found = truthy(&result);
            Ok(!found)
        })?;
        Ok(Value::Bool(found))
    });
    method(interp, proto, "every", 1, |i, this, a| {
        let mut all = true;
        each(i, this, a, |_, _, _, result| {
            all = truthy(&result);
            Ok(all)
        })?;
        Ok(Value::Bool(all))
    });
    method(interp, proto, "find", 1, |i, this, a| {
        let mut found = Value::Undefined;
        each(i, this, a, |_, _, item, result| {
            if truthy(&result) {
                found = item.clone();
                return Ok(false);
            }
            Ok(true)
        })?;
        Ok(found)
    });
    method(interp, proto, "findIndex", 1, |i, this, a| {
        let mut found = -1.0;
        each(i, this, a, |_, index, _, result| {
            if truthy(&result) {
                found = index as f64;
                return Ok(false);
            }
            Ok(true)
        })?;
        Ok(Value::Number(found))
    });
    method(interp, proto, "findLast", 1, |i, this, a| {
        let values = items(&this_items(i, this)?);
        let callback = arg(a, 0);
        for (index, value) in values.iter().enumerate().rev() {
            if truthy(&i.call(&callback, Value::Undefined, vec![value.clone(), Value::Number(index as f64), this.clone()])?) {
                return Ok(value.clone());
            }
        }
        Ok(Value::Undefined)
    });
    method(interp, proto, "findLastIndex", 1, |i, this, a| {
        let values = items(&this_items(i, this)?);
        let callback = arg(a, 0);
        for (index, value) in values.iter().enumerate().rev() {
            if truthy(&i.call(&callback, Value::Undefined, vec![value.clone(), Value::Number(index as f64), this.clone()])?) {
                return Ok(Value::Number(index as f64));
            }
        }
        Ok(Value::Number(-1.0))
    });
    method(interp, proto, "reduce", 1, |i, this, a| reduce(i, this, a, false));
    method(interp, proto, "reduceRight", 1, |i, this, a| reduce(i, this, a, true));
    method(interp, proto, "sort", 1, |i, this, a| {
        let array = this_items(i, this)?;
        let sorted = sort(i, items(&array), &arg(a, 0))?;
        set_items(&array, sorted);
        Ok(this.clone())
    });
    method(interp, proto, "fill", 1, |i, this, a| {
        let array = this_items(i, this)?;
        let mut values = items(&array);
        let start = relative(i, &arg(a, 1), values.len(), 0)?;
        let end = relative(i, &arg(a, 2), values.len(), values.len())?;
        for value in values.iter_mut().take(end).skip(start) {
            *value = arg(a, 0);
        }
        set_items(&array, values);
        Ok(this.clone())
    });
    method(interp, proto, "flat", 0, |i, this, a| {
        let values = items(&this_items(i, this)?);
        let depth = match arg(a, 0) {
            Value::Undefined => 1.0,
            d => i.to_number(&d)?,
        };
        let mut out = Vec::new();
        flatten(i, values, depth, &mut out);
        Ok(i.array(out))
    });
    method(interp, proto, "flatMap", 1, |i, this, a| {
        let mut mapped = Vec::new();
        each(i, this, a, |_, _, _, result| {
            mapped.push(result);
            Ok(true)
        })?;
        let mut out = Vec::new();
        flatten(i, mapped, 1.0, &mut out);
        Ok(i.array(out))
    });
    method(interp, proto, "at", 1, |i, this, a| {
        let values = items(&this_items(i, this)?);
        let n = i.to_number(&arg(a, 0))?;
        let n = if n.is_nan() { 0.0 } else { libm::trunc(n) };
        let index = if n < 0.0 { values.len() as f64 + n } else { n };
        Ok(if index >= 0.0 { values.get(index as usize).cloned().unwrap_or(Value::Undefined) } else { Value::Undefined })
    });
    method(interp, proto, "keys", 0, |i, this, _| {
        let length = items(&this_items(i, this)?).len();
        Ok(i.array((0..length).map(|n| Value::Number(n as f64)).collect()))
    });
    method(interp, proto, "values", 0, |i, this, _| Ok(i.array(items(&this_items(i, this)?))));
    method(interp, proto, "entries", 0, |i, this, _| {
        let values = items(&this_items(i, this)?);
        let entries = values.into_iter().enumerate().map(|(n, v)| i.array(vec![Value::Number(n as f64), v])).collect();
        Ok(i.array(entries))
    });
}

fn reduce(interp: &mut Interp, this: &Value, args: &[Value], from_right: bool) -> Thrown<Value> {
    let values = items(&this_items(interp, this)?);
    let callback = arg(args, 0);
    if !callback.is_callable() {
        return interp.throw("TypeError", "the callback is not a function");
    }
    let mut order: Vec<usize> = (0..values.len()).collect();
    if from_right {
        order.reverse();
    }
    let mut order = order.into_iter();
    let mut accumulator = match args.get(1) {
        Some(initial) => initial.clone(),
        None => match order.next() {
            Some(first) => values[first].clone(),
            None => return interp.throw("TypeError", "Reduce of empty array with no initial value"),
        },
    };
    for index in order {
        accumulator = interp.call(&callback, Value::Undefined, vec![accumulator, values[index].clone(), Value::Number(index as f64), this.clone()])?;
    }
    Ok(accumulator)
}

fn install_string(interp: &mut Interp, proto: &Obj) {
    let string = constructor(interp, "String", 1, |i, this, a| {
        let text = match a.first() {
            None => Rc::from(""),
            Some(v) => i.to_string(v)?,
        };
        Ok(into_box(this, Value::String(text), &i.protos.string.clone()))
    }, proto);
    method(interp, &string, "fromCharCode", 1, |i, _, a| {
        let mut code_units = Vec::new();
        for value in a {
            code_units.push(i.to_number(value)? as u32 as u16);
        }
        Ok(Value::string(String::from_utf16_lossy(&code_units)))
    });
    method(interp, &string, "fromCodePoint", 1, |i, _, a| {
        let mut text = String::new();
        for value in a {
            text.push(char::from_u32(i.to_number(value)? as u32).unwrap_or('\u{FFFD}'));
        }
        Ok(Value::string(text))
    });
    method(interp, proto, "toString", 0, |i, this, _| Ok(Value::String(this_string(i, this)?)));
    method(interp, proto, "valueOf", 0, |i, this, _| Ok(Value::String(this_string(i, this)?)));
    method(interp, proto, "charAt", 1, |i, this, a| {
        let text = this_string(i, this)?;
        let n = i.to_number(&arg(a, 0))?;
        let n = if n.is_nan() { 0 } else { n as usize };
        Ok(Value::string(slice16(&text, n, n + 1)))
    });
    method(interp, proto, "charCodeAt", 1, |i, this, a| {
        let text = this_string(i, this)?;
        let n = i.to_number(&arg(a, 0))?;
        let n = if n.is_nan() { 0 } else { n as usize };
        Ok(Value::Number(units(&text).get(n).map_or(f64::NAN, |&u| u as f64)))
    });
    method(interp, proto, "codePointAt", 1, |i, this, a| {
        let text = this_string(i, this)?;
        let n = i.to_number(&arg(a, 0))?;
        let n = if n.is_nan() { 0 } else { n as usize };
        let rest = slice16(&text, n, usize::MAX);
        Ok(rest.chars().next().map_or(Value::Undefined, |c| Value::Number(c as u32 as f64)))
    });
    method(interp, proto, "at", 1, |i, this, a| {
        let text = this_string(i, this)?;
        let length = length16(&text) as f64;
        let n = libm::trunc(i.to_number(&arg(a, 0))?);
        let index = if n < 0.0 { length + n } else { n };
        Ok(if index >= 0.0 && index < length { Value::string(slice16(&text, index as usize, index as usize + 1)) } else { Value::Undefined })
    });
    method(interp, proto, "indexOf", 1, |i, this, a| {
        let text = units(&this_string(i, this)?);
        let needle = units(&i.to_string(&arg(a, 0))?);
        let from = relative(i, &arg(a, 1), text.len(), 0)?;
        Ok(Value::Number(find_units(&text, &needle, from).map_or(-1.0, |n| n as f64)))
    });
    method(interp, proto, "lastIndexOf", 1, |i, this, a| {
        let text = units(&this_string(i, this)?);
        let needle = units(&i.to_string(&arg(a, 0))?);
        let found = (0..=text.len().saturating_sub(needle.len())).rev().find(|&n| text[n..].starts_with(&needle));
        Ok(Value::Number(found.map_or(-1.0, |n| n as f64)))
    });
    method(interp, proto, "includes", 1, |i, this, a| {
        let text = this_string(i, this)?;
        let needle = i.to_string(&arg(a, 0))?;
        Ok(Value::Bool(text.contains(&*needle)))
    });
    method(interp, proto, "startsWith", 1, |i, this, a| {
        let text = units(&this_string(i, this)?);
        let needle = units(&i.to_string(&arg(a, 0))?);
        let from = relative(i, &arg(a, 1), text.len(), 0)?;
        Ok(Value::Bool(text[from..].starts_with(&needle)))
    });
    method(interp, proto, "endsWith", 1, |i, this, a| {
        let text = units(&this_string(i, this)?);
        let needle = units(&i.to_string(&arg(a, 0))?);
        let end = relative(i, &arg(a, 1), text.len(), text.len())?;
        Ok(Value::Bool(text[..end].ends_with(&needle)))
    });
    method(interp, proto, "slice", 2, |i, this, a| {
        let text = this_string(i, this)?;
        let length = length16(&text);
        let start = relative(i, &arg(a, 0), length, 0)?;
        let end = relative(i, &arg(a, 1), length, length)?;
        Ok(Value::string(slice16(&text, start, end.max(start))))
    });
    method(interp, proto, "substring", 2, |i, this, a| {
        let text = this_string(i, this)?;
        let length = length16(&text) as f64;
        let clamp = |n: f64| if n.is_nan() { 0.0 } else { n.clamp(0.0, length) };
        let start = clamp(i.to_number(&arg(a, 0))?);
        let end = match arg(a, 1) {
            Value::Undefined => length,
            e => clamp(i.to_number(&e)?),
        };
        let (from, to) = if start > end { (end, start) } else { (start, end) };
        Ok(Value::string(slice16(&text, from as usize, to as usize)))
    });
    method(interp, proto, "substr", 2, |i, this, a| {
        let text = this_string(i, this)?;
        let length = length16(&text);
        let start = relative(i, &arg(a, 0), length, 0)?;
        let count = match arg(a, 1) {
            Value::Undefined => length - start,
            c => i.to_number(&c)?.max(0.0) as usize,
        };
        Ok(Value::string(slice16(&text, start, start + count)))
    });
    method(interp, proto, "toUpperCase", 0, |i, this, _| Ok(Value::string(this_string(i, this)?.to_uppercase())));
    method(interp, proto, "toLowerCase", 0, |i, this, _| Ok(Value::string(this_string(i, this)?.to_lowercase())));
    method(interp, proto, "toLocaleUpperCase", 0, |i, this, _| Ok(Value::string(this_string(i, this)?.to_uppercase())));
    method(interp, proto, "toLocaleLowerCase", 0, |i, this, _| Ok(Value::string(this_string(i, this)?.to_lowercase())));
    method(interp, proto, "trim", 0, |i, this, _| Ok(Value::str(this_string(i, this)?.trim())));
    method(interp, proto, "trimStart", 0, |i, this, _| Ok(Value::str(this_string(i, this)?.trim_start())));
    method(interp, proto, "trimEnd", 0, |i, this, _| Ok(Value::str(this_string(i, this)?.trim_end())));
    method(interp, proto, "padStart", 2, |i, this, a| pad(i, this, a, true));
    method(interp, proto, "padEnd", 2, |i, this, a| pad(i, this, a, false));
    method(interp, proto, "repeat", 1, |i, this, a| {
        let text = this_string(i, this)?;
        let count = i.to_number(&arg(a, 0))?;
        if count < 0.0 || count.is_infinite() || text.len() as f64 * count > 100_000_000.0 {
            return i.throw("RangeError", "Invalid count value");
        }
        Ok(Value::string(text.repeat(if count.is_nan() { 0 } else { count as usize })))
    });
    method(interp, proto, "concat", 1, |i, this, a| {
        let mut text = String::from(&*this_string(i, this)?);
        for value in a {
            text.push_str(&i.to_string(value)?);
        }
        Ok(Value::string(text))
    });
    method(interp, proto, "split", 2, |i, this, a| {
        let text = this_string(i, this)?;
        let limit = match arg(a, 1) {
            Value::Undefined => usize::MAX,
            l => i.to_number(&l)? as usize,
        };
        if let Some((_, regex)) = as_regexp(&arg(a, 0)) {
            let pieces = regex_split(i, &text, &regex)?;
            return Ok(i.array(pieces.into_iter().take(limit).collect()));
        }
        let pieces: Vec<Value> = match arg(a, 0) {
            Value::Undefined => vec![Value::String(text)],
            separator => {
                let separator = i.to_string(&separator)?;
                if separator.is_empty() {
                    text.chars().map(|c| Value::string(String::from(c))).collect()
                } else {
                    text.split(&*separator).map(Value::str).collect()
                }
            }
        };
        Ok(i.array(pieces.into_iter().take(limit).collect()))
    });
    method(interp, proto, "replace", 2, |i, this, a| replace(i, this, a, false));
    method(interp, proto, "replaceAll", 2, |i, this, a| replace(i, this, a, true));
    method(interp, proto, "localeCompare", 1, |i, this, a| {
        let text = this_string(i, this)?;
        let other = i.to_string(&arg(a, 0))?;
        Ok(Value::Number(match text.to_lowercase().cmp(&other.to_lowercase()).then(text.cmp(&other)) {
            core::cmp::Ordering::Less => -1.0,
            core::cmp::Ordering::Equal => 0.0,
            core::cmp::Ordering::Greater => 1.0,
        }))
    });
    method(interp, proto, "normalize", 0, |i, this, _| Ok(Value::String(this_string(i, this)?)));
}

fn pad(interp: &mut Interp, this: &Value, args: &[Value], start: bool) -> Thrown<Value> {
    let text = this_string(interp, this)?;
    let target = interp.to_number(&arg(args, 0))?;
    let filler = match arg(args, 1) {
        Value::Undefined => Rc::from(" "),
        f => interp.to_string(&f)?,
    };
    let length = length16(&text);
    if target.is_nan() || target as usize <= length || filler.is_empty() || target > 100_000_000.0 {
        return Ok(Value::String(text));
    }
    let needed = target as usize - length;
    let fill: String = filler.chars().cycle().take(needed).collect();
    Ok(Value::string(if start { format!("{fill}{text}") } else { format!("{text}{fill}") }))
}

fn replace(interp: &mut Interp, this: &Value, args: &[Value], all: bool) -> Thrown<Value> {
    if let Some((object, regex)) = as_regexp(&arg(args, 0)) {
        if all && !regex.flags.global {
            return interp.throw("TypeError", "replaceAll must be called with a global RegExp");
        }
        let text = this_string(interp, this)?;
        return regex_replace(interp, &text, &object, &regex, &arg(args, 1));
    }
    let text = this_string(interp, this)?;
    let pattern = interp.to_string(&arg(args, 0))?;
    let replacement = arg(args, 1);
    let mut out = String::new();
    let mut rest: &str = &text;
    let mut offset = 0;
    loop {
        let Some(at) = rest.find(&*pattern) else { break };
        out.push_str(&rest[..at]);
        let with = if replacement.is_callable() {
            let result = interp.call(&replacement, Value::Undefined, vec![Value::String(pattern.clone()), Value::Number((offset + at) as f64), Value::String(text.clone())])?;
            interp.to_string(&result)?
        } else {
            let template = interp.to_string(&replacement)?;
            Rc::from(template.replace("$&", &pattern).replace("$$", "$"))
        };
        out.push_str(&with);
        let advance = at + pattern.len().max(1);
        if pattern.is_empty() {
            out.push_str(rest.get(at..advance.min(rest.len())).unwrap_or(""));
        }
        offset += advance;
        rest = rest.get(advance.min(rest.len())..).unwrap_or("");
        if !all || rest.is_empty() && !pattern.is_empty() {
            break;
        }
    }
    out.push_str(rest);
    Ok(Value::string(out))
}

fn install_math(interp: &mut Interp) {
    let math = interp.object();
    for (name, value) in [
        ("PI", core::f64::consts::PI),
        ("E", core::f64::consts::E),
        ("LN2", core::f64::consts::LN_2),
        ("LN10", core::f64::consts::LN_10),
        ("LOG2E", core::f64::consts::LOG2_E),
        ("LOG10E", core::f64::consts::LOG10_E),
        ("SQRT2", core::f64::consts::SQRT_2),
        ("SQRT1_2", core::f64::consts::FRAC_1_SQRT_2),
    ] {
        constant(&math, name, Value::Number(value));
    }
    let unary: [(&str, Native); 22] = [
        ("abs", |i, _, a| Ok(Value::Number(i.to_number(&arg(a, 0))?.abs()))),
        ("floor", |i, _, a| Ok(Value::Number(libm::floor(i.to_number(&arg(a, 0))?)))),
        ("ceil", |i, _, a| Ok(Value::Number(libm::ceil(i.to_number(&arg(a, 0))?)))),
        ("round", |i, _, a| {
            let n = i.to_number(&arg(a, 0))?;
            Ok(Value::Number(if n.is_finite() { libm::floor(n + 0.5) } else { n }))
        }),
        ("trunc", |i, _, a| Ok(Value::Number(libm::trunc(i.to_number(&arg(a, 0))?)))),
        ("sign", |i, _, a| {
            let n = i.to_number(&arg(a, 0))?;
            Ok(Value::Number(if n > 0.0 { 1.0 } else if n < 0.0 { -1.0 } else { n }))
        }),
        ("sqrt", |i, _, a| Ok(Value::Number(libm::sqrt(i.to_number(&arg(a, 0))?)))),
        ("cbrt", |i, _, a| Ok(Value::Number(libm::cbrt(i.to_number(&arg(a, 0))?)))),
        ("exp", |i, _, a| Ok(Value::Number(libm::exp(i.to_number(&arg(a, 0))?)))),
        ("expm1", |i, _, a| Ok(Value::Number(libm::expm1(i.to_number(&arg(a, 0))?)))),
        ("log", |i, _, a| Ok(Value::Number(libm::log(i.to_number(&arg(a, 0))?)))),
        ("log1p", |i, _, a| Ok(Value::Number(libm::log1p(i.to_number(&arg(a, 0))?)))),
        ("log2", |i, _, a| Ok(Value::Number(libm::log2(i.to_number(&arg(a, 0))?)))),
        ("log10", |i, _, a| Ok(Value::Number(libm::log10(i.to_number(&arg(a, 0))?)))),
        ("sin", |i, _, a| Ok(Value::Number(libm::sin(i.to_number(&arg(a, 0))?)))),
        ("cos", |i, _, a| Ok(Value::Number(libm::cos(i.to_number(&arg(a, 0))?)))),
        ("tan", |i, _, a| Ok(Value::Number(libm::tan(i.to_number(&arg(a, 0))?)))),
        ("asin", |i, _, a| Ok(Value::Number(libm::asin(i.to_number(&arg(a, 0))?)))),
        ("acos", |i, _, a| Ok(Value::Number(libm::acos(i.to_number(&arg(a, 0))?)))),
        ("atan", |i, _, a| Ok(Value::Number(libm::atan(i.to_number(&arg(a, 0))?)))),
        ("sinh", |i, _, a| Ok(Value::Number(libm::sinh(i.to_number(&arg(a, 0))?)))),
        ("tanh", |i, _, a| Ok(Value::Number(libm::tanh(i.to_number(&arg(a, 0))?)))),
    ];
    for (name, f) in unary {
        method(interp, &math, name, 1, f);
    }
    method(interp, &math, "atan2", 2, |i, _, a| Ok(Value::Number(libm::atan2(i.to_number(&arg(a, 0))?, i.to_number(&arg(a, 1))?))));
    method(interp, &math, "pow", 2, |i, _, a| i.binary("**", arg(a, 0), arg(a, 1)));
    method(interp, &math, "max", 2, |i, _, a| {
        let mut best = f64::NEG_INFINITY;
        for value in a {
            let n = i.to_number(value)?;
            if n.is_nan() {
                return Ok(Value::Number(f64::NAN));
            }
            best = best.max(n);
        }
        Ok(Value::Number(best))
    });
    method(interp, &math, "min", 2, |i, _, a| {
        let mut best = f64::INFINITY;
        for value in a {
            let n = i.to_number(value)?;
            if n.is_nan() {
                return Ok(Value::Number(f64::NAN));
            }
            best = best.min(n);
        }
        Ok(Value::Number(best))
    });
    method(interp, &math, "hypot", 2, |i, _, a| {
        let mut sum = 0.0;
        for value in a {
            let n = i.to_number(value)?;
            sum += n * n;
        }
        Ok(Value::Number(libm::sqrt(sum)))
    });
    method(interp, &math, "random", 0, |i, _, _| {
        // xorshift64*: plenty for scripts (not for secrets).
        let mut x = i.random;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        i.random = x;
        Ok(Value::Number((x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64))
    });
    method(interp, &math, "imul", 2, |i, _, a| {
        let x = number::to_int32(i.to_number(&arg(a, 0))?);
        let y = number::to_int32(i.to_number(&arg(a, 1))?);
        Ok(Value::Number(x.wrapping_mul(y) as f64))
    });
    method(interp, &math, "clz32", 1, |i, _, a| Ok(Value::Number((number::to_int32(i.to_number(&arg(a, 0))?) as u32).leading_zeros() as f64)));
    interp.global.define("Math", Value::Object(math), false);
}

fn install_json(interp: &mut Interp) {
    let json = interp.object();
    method(interp, &json, "stringify", 3, |i, _, a| {
        let indent = match arg(a, 2) {
            Value::Number(n) => " ".repeat((n as usize).min(10)),
            Value::String(s) => s.chars().take(10).collect(),
            _ => String::new(),
        };
        let mut out = String::new();
        let mut seen = Vec::new();
        let written = stringify(i, &arg(a, 0), &arg(a, 1), &indent, 0, &mut seen, &mut out)?;
        Ok(if written { Value::string(out) } else { Value::Undefined })
    });
    method(interp, &json, "parse", 2, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        let mut reader = JsonReader { text: text.as_bytes(), at: 0, depth: 0 };
        let value = reader.value(i)?;
        reader.space();
        if reader.at != reader.text.len() {
            return i.throw("SyntaxError", "Unexpected text after JSON");
        }
        Ok(value)
    });
    interp.global.define("JSON", Value::Object(json), false);
}

fn quote(text: &str, out: &mut String) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Writes `value` as JSON; returns false if it has no JSON form
/// (undefined, a function).
fn stringify(interp: &mut Interp, value: &Value, replacer: &Value, indent: &str, depth: usize, seen: &mut Vec<Obj>, out: &mut String) -> Thrown<bool> {
    let mut value = value.clone();
    if let Value::Object(_) = &value {
        let to_json = interp.get(&value, "toJSON")?;
        if to_json.is_callable() {
            value = interp.call(&to_json, value.clone(), Vec::new())?;
        }
    }
    let unboxed = match &value {
        Value::Object(o) => match &o.borrow().kind {
            Kind::Boxed(inner) => Some(inner.clone()),
            _ => None,
        },
        _ => None,
    };
    if let Some(inner) = unboxed {
        value = inner;
    }
    match &value {
        Value::Undefined => return Ok(false),
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&if n.is_finite() { number::to_string(*n) } else { String::from("null") }),
        Value::String(s) => quote(s, out),
        Value::Object(o) => {
            if value.is_callable() {
                return Ok(false);
            }
            if seen.iter().any(|s| s.same(o)) || depth > 100 {
                return interp.throw("TypeError", "Converting circular structure to JSON");
            }
            seen.push(o.clone());
            let newline = |out: &mut String, level: usize| {
                if !indent.is_empty() {
                    out.push('\n');
                    for _ in 0..level {
                        out.push_str(indent);
                    }
                }
            };
            let is_array = matches!(o.borrow().kind, Kind::Array(_));
            if is_array {
                out.push('[');
                let values = items(o);
                for (n, item) in values.iter().enumerate() {
                    if n > 0 {
                        out.push(',');
                    }
                    newline(out, depth + 1);
                    if !stringify(interp, item, replacer, indent, depth + 1, seen, out)? {
                        out.push_str("null");
                    }
                }
                if !values.is_empty() {
                    newline(out, depth);
                }
                out.push(']');
            } else {
                out.push('{');
                let keys: Vec<Rc<str>> = match replacer {
                    Value::Object(r) if matches!(r.borrow().kind, Kind::Array(_)) => {
                        let mut allowed = Vec::new();
                        for k in items(r) {
                            allowed.push(interp.to_key(&k)?);
                        }
                        allowed
                    }
                    _ => interp.keys(&value, false),
                };
                let mut first = true;
                for key in keys {
                    let mut item = interp.get(&value, &key)?;
                    if replacer.is_callable() {
                        item = interp.call(replacer, value.clone(), vec![Value::String(key.clone()), item])?;
                    }
                    let mark = out.len();
                    if !first {
                        out.push(',');
                    }
                    newline(out, depth + 1);
                    quote(&key, out);
                    out.push(':');
                    if !indent.is_empty() {
                        out.push(' ');
                    }
                    if stringify(interp, &item, replacer, indent, depth + 1, seen, out)? {
                        first = false;
                    } else {
                        out.truncate(mark);
                    }
                }
                if !first {
                    newline(out, depth);
                }
                out.push('}');
            }
            seen.pop();
        }
    }
    Ok(true)
}

struct JsonReader<'a> {
    text: &'a [u8],
    at: usize,
    depth: usize,
}

impl JsonReader<'_> {
    fn space(&mut self) {
        while self.at < self.text.len() && matches!(self.text[self.at], b' ' | b'\t' | b'\n' | b'\r') {
            self.at += 1;
        }
    }

    fn fail<T>(&self, interp: &Interp) -> Thrown<T> {
        interp.throw("SyntaxError", format!("Unexpected token in JSON at position {}", self.at))
    }

    fn value(&mut self, interp: &mut Interp) -> Thrown<Value> {
        self.space();
        self.depth += 1;
        if self.depth > 200 {
            return interp.throw("SyntaxError", "JSON nested too deeply");
        }
        let value = match self.text.get(self.at) {
            Some(b'{') => {
                self.at += 1;
                let object = interp.object();
                self.space();
                if self.text.get(self.at) == Some(&b'}') {
                    self.at += 1;
                } else {
                    loop {
                        self.space();
                        if self.text.get(self.at) != Some(&b'"') {
                            return self.fail(interp);
                        }
                        let key = self.string(interp)?;
                        self.space();
                        if self.text.get(self.at) != Some(&b':') {
                            return self.fail(interp);
                        }
                        self.at += 1;
                        let item = self.value(interp)?;
                        object.define(&key, item, true);
                        self.space();
                        match self.text.get(self.at) {
                            Some(b',') => self.at += 1,
                            Some(b'}') => {
                                self.at += 1;
                                break;
                            }
                            _ => return self.fail(interp),
                        }
                    }
                }
                Value::Object(object)
            }
            Some(b'[') => {
                self.at += 1;
                let mut values = Vec::new();
                self.space();
                if self.text.get(self.at) == Some(&b']') {
                    self.at += 1;
                } else {
                    loop {
                        values.push(self.value(interp)?);
                        self.space();
                        match self.text.get(self.at) {
                            Some(b',') => self.at += 1,
                            Some(b']') => {
                                self.at += 1;
                                break;
                            }
                            _ => return self.fail(interp),
                        }
                    }
                }
                interp.array(values)
            }
            Some(b'"') => Value::string(self.string(interp)?),
            Some(b't') if self.text[self.at..].starts_with(b"true") => {
                self.at += 4;
                Value::Bool(true)
            }
            Some(b'f') if self.text[self.at..].starts_with(b"false") => {
                self.at += 5;
                Value::Bool(false)
            }
            Some(b'n') if self.text[self.at..].starts_with(b"null") => {
                self.at += 4;
                Value::Null
            }
            Some(b'-' | b'0'..=b'9') => {
                let start = self.at;
                self.at += 1;
                while self.at < self.text.len() && matches!(self.text[self.at], b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-') {
                    self.at += 1;
                }
                let text = core::str::from_utf8(&self.text[start..self.at]).unwrap_or("");
                match text.parse::<f64>() {
                    Ok(n) => Value::Number(n),
                    Err(_) => return self.fail(interp),
                }
            }
            _ => return self.fail(interp),
        };
        self.depth -= 1;
        Ok(value)
    }

    fn string(&mut self, interp: &Interp) -> Thrown<String> {
        self.at += 1;
        let mut out = String::new();
        let mut pending_high: Option<u16> = None;
        loop {
            let Some(&byte) = self.text.get(self.at) else { return self.fail(interp) };
            match byte {
                b'"' => {
                    self.at += 1;
                    return Ok(out);
                }
                b'\\' => {
                    let escape = self.text.get(self.at + 1).copied();
                    self.at += 2;
                    let c = match escape {
                        Some(b'n') => '\n',
                        Some(b't') => '\t',
                        Some(b'r') => '\r',
                        Some(b'b') => '\u{8}',
                        Some(b'f') => '\u{C}',
                        Some(b'/') => '/',
                        Some(b'\\') => '\\',
                        Some(b'"') => '"',
                        Some(b'u') => {
                            let hex = self.text.get(self.at..self.at + 4).and_then(|h| core::str::from_utf8(h).ok()).and_then(|h| u16::from_str_radix(h, 16).ok());
                            let Some(unit) = hex else { return self.fail(interp) };
                            self.at += 4;
                            if (0xD800..0xDC00).contains(&unit) {
                                pending_high = Some(unit);
                                continue;
                            }
                            if let Some(high) = pending_high.take() {
                                out.push_str(&String::from_utf16_lossy(&[high, unit]));
                                continue;
                            }
                            char::from_u32(unit as u32).unwrap_or('\u{FFFD}')
                        }
                        _ => return self.fail(interp),
                    };
                    out.push(c);
                }
                _ => {
                    let rest = core::str::from_utf8(&self.text[self.at..]).unwrap_or("");
                    let Some(c) = rest.chars().next() else { return self.fail(interp) };
                    if (c as u32) < 0x20 {
                        return self.fail(interp);
                    }
                    out.push(c);
                    self.at += c.len_utf8();
                }
            }
        }
    }
}

fn this_map(interp: &Interp, this: &Value) -> Thrown<Obj> {
    match this {
        Value::Object(o) if matches!(o.borrow().kind, Kind::Map(_) | Kind::Set(_)) => Ok(o.clone()),
        _ => interp.throw("TypeError", "a Map or Set method was used on something else"),
    }
}

fn install_collections(interp: &mut Interp) {
    let map_proto = interp.protos.map.clone();
    let set_proto = interp.protos.set.clone();
    constructor(interp, "Map", 0, |i, this, a| {
        let Value::Object(o) = this else { return i.throw("TypeError", "Constructor Map requires 'new'") };
        let mut entries: Vec<(Value, Value)> = Vec::new();
        if !arg(a, 0).is_nullish() {
            for entry in i.iterate(&arg(a, 0))? {
                let key = i.get(&entry, "0")?;
                let value = i.get(&entry, "1")?;
                match entries.iter_mut().find(|(k, _)| same_value_zero(k, &key)) {
                    Some(slot) => slot.1 = value,
                    None => entries.push((key, value)),
                }
            }
        }
        o.borrow_mut().kind = Kind::Map(entries);
        Ok(this.clone())
    }, &map_proto);
    constructor(interp, "Set", 0, |i, this, a| {
        let Value::Object(o) = this else { return i.throw("TypeError", "Constructor Set requires 'new'") };
        let mut values: Vec<Value> = Vec::new();
        if !arg(a, 0).is_nullish() {
            for value in i.iterate(&arg(a, 0))? {
                if !values.iter().any(|v| same_value_zero(v, &value)) {
                    values.push(value);
                }
            }
        }
        o.borrow_mut().kind = Kind::Set(values);
        Ok(this.clone())
    }, &set_proto);
    for proto in [&map_proto, &set_proto] {
        getter(interp, proto, "size", |i, this, _| {
            let o = this_map(i, this)?;
            let size = match &o.borrow().kind {
                Kind::Map(entries) => entries.len(),
                Kind::Set(values) => values.len(),
                _ => 0,
            };
            Ok(Value::Number(size as f64))
        });
        method(interp, proto, "has", 1, |i, this, a| {
            let o = this_map(i, this)?;
            let key = arg(a, 0);
            Ok(Value::Bool(match &o.borrow().kind {
                Kind::Map(entries) => entries.iter().any(|(k, _)| same_value_zero(k, &key)),
                Kind::Set(values) => values.iter().any(|v| same_value_zero(v, &key)),
                _ => false,
            }))
        });
        method(interp, proto, "delete", 1, |i, this, a| {
            let o = this_map(i, this)?;
            let key = arg(a, 0);
            let mut b = o.borrow_mut();
            let removed = match &mut b.kind {
                Kind::Map(entries) => entries.iter().position(|(k, _)| same_value_zero(k, &key)).map(|n| entries.remove(n)).is_some(),
                Kind::Set(values) => values.iter().position(|v| same_value_zero(v, &key)).map(|n| values.remove(n)).is_some(),
                _ => false,
            };
            Ok(Value::Bool(removed))
        });
        method(interp, proto, "clear", 0, |i, this, _| {
            let o = this_map(i, this)?;
            match &mut o.borrow_mut().kind {
                Kind::Map(entries) => entries.clear(),
                Kind::Set(values) => values.clear(),
                _ => {}
            }
            Ok(Value::Undefined)
        });
        method(interp, proto, "forEach", 1, |i, this, a| {
            let o = this_map(i, this)?;
            let pairs: Vec<(Value, Value)> = match &o.borrow().kind {
                Kind::Map(entries) => entries.clone(),
                Kind::Set(values) => values.iter().map(|v| (v.clone(), v.clone())).collect(),
                _ => Vec::new(),
            };
            let callback = arg(a, 0);
            for (key, value) in pairs {
                i.call(&callback, arg(a, 1), vec![value, key, this.clone()])?;
            }
            Ok(Value::Undefined)
        });
        method(interp, proto, "keys", 0, |i, this, _| {
            let o = this_map(i, this)?;
            let keys = match &o.borrow().kind {
                Kind::Map(entries) => entries.iter().map(|(k, _)| k.clone()).collect(),
                Kind::Set(values) => values.clone(),
                _ => Vec::new(),
            };
            Ok(i.array(keys))
        });
        method(interp, proto, "values", 0, |i, this, _| {
            let o = this_map(i, this)?;
            let values = match &o.borrow().kind {
                Kind::Map(entries) => entries.iter().map(|(_, v)| v.clone()).collect(),
                Kind::Set(values) => values.clone(),
                _ => Vec::new(),
            };
            Ok(i.array(values))
        });
        method(interp, proto, "entries", 0, |i, this, _| {
            let o = this_map(i, this)?;
            let pairs: Vec<(Value, Value)> = match &o.borrow().kind {
                Kind::Map(entries) => entries.clone(),
                Kind::Set(values) => values.iter().map(|v| (v.clone(), v.clone())).collect(),
                _ => Vec::new(),
            };
            let entries = pairs.into_iter().map(|(k, v)| i.array(vec![k, v])).collect();
            Ok(i.array(entries))
        });
    }
    method(interp, &map_proto, "get", 1, |i, this, a| {
        let o = this_map(i, this)?;
        let key = arg(a, 0);
        Ok(match &o.borrow().kind {
            Kind::Map(entries) => entries.iter().find(|(k, _)| same_value_zero(k, &key)).map_or(Value::Undefined, |(_, v)| v.clone()),
            _ => Value::Undefined,
        })
    });
    method(interp, &map_proto, "set", 2, |i, this, a| {
        let o = this_map(i, this)?;
        let (key, value) = (arg(a, 0), arg(a, 1));
        if let Kind::Map(entries) = &mut o.borrow_mut().kind {
            match entries.iter_mut().find(|(k, _)| same_value_zero(k, &key)) {
                Some(slot) => slot.1 = value,
                None => entries.push((key, value)),
            }
        }
        Ok(this.clone())
    });
    method(interp, &set_proto, "add", 1, |i, this, a| {
        let o = this_map(i, this)?;
        let value = arg(a, 0);
        if let Kind::Set(values) = &mut o.borrow_mut().kind
            && !values.iter().any(|v| same_value_zero(v, &value))
        {
            values.push(value);
        }
        Ok(this.clone())
    });
}

/// Year, month (1-12), day from days since 1970.
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let mp = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (year_of_era + era * 400 + (month <= 2) as i64, month, day)
}

fn this_date(interp: &Interp, this: &Value) -> Thrown<f64> {
    match this {
        Value::Object(o) => match o.borrow().kind {
            Kind::Date(ms) => Ok(ms),
            _ => interp.throw("TypeError", "this is not a Date object."),
        },
        _ => interp.throw("TypeError", "this is not a Date object."),
    }
}

fn iso(ms: f64) -> Option<String> {
    if !ms.is_finite() {
        return None;
    }
    let days = libm::floor(ms / 86_400_000.0) as i64;
    let rest = ms - days as f64 * 86_400_000.0;
    let (year, month, day) = civil(days);
    let seconds = (rest / 1000.0) as u64;
    Some(format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z", seconds / 3600, seconds / 60 % 60, seconds % 60, rest as u64 % 1000))
}

/// "2024-05-06", "2024-05-06T07:08:09.123Z" and the like.
fn parse_date(text: &str) -> f64 {
    let text = text.trim();
    let number = |range: core::ops::Range<usize>| text.get(range).and_then(|t| t.parse::<u32>().ok());
    let (Some(year), month, day) = (number(0..4), number(5..7).unwrap_or(1), number(8..10).unwrap_or(1)) else { return f64::NAN };
    let (hour, minute, second) = (number(11..13).unwrap_or(0), number(14..16).unwrap_or(0), number(17..19).unwrap_or(0));
    let millis = number(20..23).unwrap_or(0);
    crate::seconds(year as i64, month, day, hour, minute, second) as f64 * 1000.0 + millis as f64
}

fn install_date(interp: &mut Interp) {
    let proto = interp.protos.date.clone();
    let date = constructor(interp, "Date", 7, |i, this, a| {
        let now = (i.clock)();
        let Value::Object(o) = this else { return Ok(Value::string(iso(now).unwrap_or_default())) };
        if o.same(&i.global) {
            return Ok(Value::string(iso(now).unwrap_or_default()));
        }
        let ms = match a {
            [] => now,
            [Value::String(s)] => parse_date(s),
            [Value::Object(d)] if matches!(d.borrow().kind, Kind::Date(_)) => this_date(i, &a[0])?,
            [single] => i.to_number(single)?,
            parts => {
                let mut numbers = [0f64; 7];
                numbers[2] = 1.0;
                for (n, value) in parts.iter().take(7).enumerate() {
                    numbers[n] = i.to_number(value)?;
                }
                crate::seconds(numbers[0] as i64, numbers[1] as u32 + 1, numbers[2] as u32, numbers[3] as u32, numbers[4] as u32, numbers[5] as u32) as f64 * 1000.0 + numbers[6]
            }
        };
        o.borrow_mut().kind = Kind::Date(ms);
        Ok(this.clone())
    }, &proto);
    method(interp, &date, "now", 0, |i, _, _| Ok(Value::Number(libm::floor((i.clock)()))));
    method(interp, &date, "parse", 1, |i, _, a| {
        let text = i.to_string(&arg(a, 0))?;
        Ok(Value::Number(parse_date(&text)))
    });
    method(interp, &proto, "getTime", 0, |i, this, _| Ok(Value::Number(this_date(i, this)?)));
    method(interp, &proto, "valueOf", 0, |i, this, _| Ok(Value::Number(this_date(i, this)?)));
    method(interp, &proto, "toISOString", 0, |i, this, _| match iso(this_date(i, this)?) {
        Some(text) => Ok(Value::string(text)),
        None => i.throw("RangeError", "Invalid time value"),
    });
    method(interp, &proto, "toJSON", 0, |i, this, _| Ok(iso(this_date(i, this)?).map_or(Value::Null, Value::string)));
    method(interp, &proto, "toString", 0, |i, this, _| Ok(Value::string(iso(this_date(i, this)?).unwrap_or_else(|| String::from("Invalid Date")))));
    method(interp, &proto, "getTimezoneOffset", 0, |_, _, _| Ok(Value::Number(0.0)));
    let parts: [(&str, Native); 8] = [
        ("getFullYear", |i, t, _| date_part(i, t, 0)),
        ("getMonth", |i, t, _| date_part(i, t, 1)),
        ("getDate", |i, t, _| date_part(i, t, 2)),
        ("getHours", |i, t, _| date_part(i, t, 3)),
        ("getMinutes", |i, t, _| date_part(i, t, 4)),
        ("getSeconds", |i, t, _| date_part(i, t, 5)),
        ("getMilliseconds", |i, t, _| date_part(i, t, 6)),
        ("getDay", |i, t, _| date_part(i, t, 7)),
    ];
    for (name, f) in parts {
        method(interp, &proto, name, 0, f);
        let utc = format!("getUTC{}", &name[3..]);
        method(interp, &proto, &utc, 0, f);
    }
}

fn date_part(interp: &Interp, this: &Value, part: usize) -> Thrown<Value> {
    let ms = this_date(interp, this)?;
    if !ms.is_finite() {
        return Ok(Value::Number(f64::NAN));
    }
    let days = libm::floor(ms / 86_400_000.0) as i64;
    let rest = (ms - days as f64 * 86_400_000.0) as u64;
    let (year, month, day) = civil(days);
    Ok(Value::Number(match part {
        0 => year as f64,
        1 => (month - 1) as f64,
        2 => day as f64,
        3 => (rest / 3_600_000) as f64,
        4 => (rest / 60_000 % 60) as f64,
        5 => (rest / 1000 % 60) as f64,
        6 => (rest % 1000) as f64,
        _ => (days + 4).rem_euclid(7) as f64,
    }))
}

/// A value as a console shows it: strings quoted inside arrays and
/// objects, objects and arrays spelled out (two levels deep).
pub fn inspect(interp: &mut Interp, value: &Value, depth: usize) -> String {
    match value {
        Value::Undefined => String::from("undefined"),
        Value::Null => String::from("null"),
        Value::Bool(b) => String::from(if *b { "true" } else { "false" }),
        Value::Number(n) => number::to_string(*n),
        Value::String(s) if depth == 0 => String::from(&**s),
        Value::String(s) => format!("'{}'", s.replace('\\', "\\\\").replace('\'', "\\'").replace('\n', "\\n")),
        Value::Object(o) => {
            enum Shape {
                Array(Vec<Value>),
                Function(String),
                Error,
                Map(Vec<(Value, Value)>),
                Set(Vec<Value>),
                Date(f64),
                Boxed(Value),
                /// A promise: pending (None), or its outcome (rejected?).
                Promise(Option<(bool, Value)>),
                Plain,
                Host,
            }
            let shape = match &o.borrow().kind {
                Kind::Array(items) => Shape::Array(items.clone()),
                Kind::Function(Func::Class { def, .. }) => Shape::Function(format!("[class {}]", def.name.as_deref().unwrap_or("(anonymous)"))),
                Kind::Function(_) => Shape::Function(String::new()),
                Kind::Error => Shape::Error,
                Kind::Map(entries) => Shape::Map(entries.clone()),
                Kind::Set(values) => Shape::Set(values.clone()),
                Kind::Date(ms) => Shape::Date(*ms),
                Kind::Boxed(inner) => Shape::Boxed(inner.clone()),
                Kind::RegExp(regex) => Shape::Function(format!("/{}/{}", regex.source, regex.flags.text())),
                Kind::Promise(PromiseState::Pending(_)) => Shape::Promise(None),
                Kind::Promise(PromiseState::Fulfilled(v)) => Shape::Promise(Some((false, v.clone()))),
                Kind::Promise(PromiseState::Rejected(v)) => Shape::Promise(Some((true, v.clone()))),
                Kind::Plain => Shape::Plain,
                Kind::Host(_) => Shape::Host,
            };
            let nested = |interp: &mut Interp, v: &Value| inspect(interp, v, depth + 1);
            match shape {
                Shape::Function(class) if !class.is_empty() => class,
                Shape::Function(_) => {
                    let name = interp.get(value, "name").ok().and_then(|n| if let Value::String(s) = n { Some(s) } else { None });
                    match name.filter(|n| !n.is_empty()) {
                        Some(name) => format!("[Function: {name}]"),
                        None => String::from("[Function (anonymous)]"),
                    }
                }
                Shape::Error => interp.describe(value),
                Shape::Host => match interp.describe_host {
                    Some(describe) => describe(interp, value),
                    None => String::from("[object]"),
                },
                Shape::Date(ms) => iso(ms).unwrap_or_else(|| String::from("Invalid Date")),
                Shape::Promise(None) => String::from("Promise { <pending> }"),
                Shape::Promise(Some((rejected, value))) => format!("Promise {{ {}{} }}", if rejected { "<rejected> " } else { "" }, nested(interp, &value)),
                Shape::Boxed(inner) => format!("[{}: {}]", crate::interp::type_of(&inner), inspect(interp, &inner, depth + 1)),
                _ if depth > 2 => String::from(if matches!(shape, Shape::Array(_)) { "[Array]" } else { "[Object]" }),
                Shape::Array(values) => {
                    let parts: Vec<String> = values.iter().take(100).map(|v| nested(interp, v)).collect();
                    let more = if values.len() > 100 { format!(", ... {} more items", values.len() - 100) } else { String::new() };
                    if parts.is_empty() { String::from("[]") } else { format!("[ {}{more} ]", parts.join(", ")) }
                }
                Shape::Map(entries) => {
                    let parts: Vec<String> = entries.iter().map(|(k, v)| format!("{} => {}", nested(interp, k), nested(interp, v))).collect();
                    format!("Map({}) {{{}}}", entries.len(), if parts.is_empty() { String::new() } else { format!(" {} ", parts.join(", ")) })
                }
                Shape::Set(values) => {
                    let parts: Vec<String> = values.iter().map(|v| nested(interp, v)).collect();
                    format!("Set({}) {{{}}}", values.len(), if parts.is_empty() { String::new() } else { format!(" {} ", parts.join(", ")) })
                }
                Shape::Plain => {
                    let keys = interp.keys(value, false);
                    let mut parts = Vec::new();
                    for key in keys.iter().take(50) {
                        let shown_key = if key.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') && !key.is_empty() { key.to_string() } else { format!("'{key}'") };
                        let item = interp.get(value, key).unwrap_or(Value::Undefined);
                        parts.push(format!("{shown_key}: {}", nested(interp, &item)));
                    }
                    if parts.is_empty() { String::from("{}") } else { format!("{{ {} }}", parts.join(", ")) }
                }
            }
        }
    }
}

// Regular expressions.

use crate::regex::{Match, Regex, Text};

fn as_regexp(value: &Value) -> Option<(Obj, Rc<Regex>)> {
    match value {
        Value::Object(o) => match &o.borrow().kind {
            Kind::RegExp(regex) => Some((o.clone(), regex.clone())),
            _ => None,
        },
        _ => None,
    }
}

fn this_regexp(interp: &Interp, this: &Value) -> Thrown<(Obj, Rc<Regex>)> {
    as_regexp(this).ok_or_else(|| interp.error("TypeError", "a RegExp method was used on something that isn't a RegExp"))
}

/// A RegExp from a pattern written as a string (as `match` and friends make
/// one when given a string).
fn regexp_from(interp: &mut Interp, value: &Value, flags: &str) -> Thrown<(Obj, Rc<Regex>)> {
    if let Some(found) = as_regexp(value) {
        return Ok(found);
    }
    let pattern = match value {
        Value::Undefined => Rc::from("(?:)"),
        other => interp.to_string(other)?,
    };
    let regex = Rc::new(Regex::new(&pattern, flags).map_err(|e| interp.error("SyntaxError", e))?);
    Ok((interp.make_regexp(regex.clone()), regex))
}

/// The next match from the RegExp's `lastIndex` (for global and sticky
/// ones, which move it on; others search from the start).
fn regexp_next(interp: &mut Interp, object: &Obj, regex: &Regex, text: &Text) -> Thrown<Option<Match>> {
    let tracks = regex.flags.global || regex.flags.sticky;
    let target = Value::Object(object.clone());
    let last = if tracks {
        let value = interp.get(&target, "lastIndex")?;
        let n = interp.to_number(&value)?;
        if n.is_nan() || n < 0.0 { 0 } else { n as usize }
    } else {
        0
    };
    if last > text.length() {
        interp.put(&target, "lastIndex", Value::Number(0.0))?;
        return Ok(None);
    }
    let found = regex.find_at(&text.chars, text.char_at(last)).map_err(|e| interp.error("RangeError", e))?;
    if tracks {
        let next = found.as_ref().map_or(0, |m| text.unit(m.end));
        interp.put(&target, "lastIndex", Value::Number(next as f64))?;
    }
    Ok(found)
}

/// Every match, from the start (an empty match moves on by a character).
fn all_matches(interp: &Interp, regex: &Regex, text: &Text) -> Thrown<Vec<Match>> {
    let mut matches = Vec::new();
    let mut from = 0;
    while from <= text.chars.len() {
        let Some(m) = regex.find_at(&text.chars, from).map_err(|e| interp.error("RangeError", e))? else { break };
        from = if m.end == m.start { m.end + 1 } else { m.end };
        matches.push(m);
        if matches.len() > 10_000_000 {
            break;
        }
    }
    Ok(matches)
}

fn captures(text: &Text, m: &Match) -> Vec<Value> {
    m.groups.iter().map(|g| g.map_or(Value::Undefined, |(s, e)| Value::string(text.slice(s, e)))).collect()
}

fn named_groups(interp: &Interp, regex: &Regex, text: &Text, m: &Match) -> Value {
    if regex.names.is_empty() {
        return Value::Undefined;
    }
    let groups = interp.object();
    for (name, index) in &regex.names {
        let value = m.groups.get(index - 1).copied().flatten().map_or(Value::Undefined, |(s, e)| Value::string(text.slice(s, e)));
        groups.define(name, value, true);
    }
    Value::Object(groups)
}

/// What `exec` gives: the match and its groups, with `index`, `input` and
/// `groups`.
fn match_result(interp: &Interp, regex: &Regex, text: &Text, input: &Rc<str>, m: &Match) -> Value {
    let mut items = vec![Value::string(text.slice(m.start, m.end))];
    items.extend(captures(text, m));
    let result = interp.array(items);
    if let Value::Object(o) = &result {
        o.define("index", Value::Number(text.unit(m.start) as f64), true);
        o.define("input", Value::String(input.clone()), true);
        o.define("groups", named_groups(interp, regex, text, m), true);
    }
    result
}

/// A replacement string with its `$` patterns filled in.
fn expand(template: &str, matched: &str, groups: &[Value], named: &Value, before: &str, after: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = template.chars().collect();
    let mut at = 0;
    let group = |n: usize| match groups.get(n.wrapping_sub(1)) {
        Some(Value::String(s)) => String::from(&**s),
        _ => String::new(),
    };
    while at < chars.len() {
        let c = chars[at];
        if c != '$' || at + 1 >= chars.len() {
            out.push(c);
            at += 1;
            continue;
        }
        match chars[at + 1] {
            '$' => {
                out.push('$');
                at += 2;
            }
            '&' => {
                out.push_str(matched);
                at += 2;
            }
            '`' => {
                out.push_str(before);
                at += 2;
            }
            '\'' => {
                out.push_str(after);
                at += 2;
            }
            d if d.is_ascii_digit() => {
                let one = d.to_digit(10).unwrap() as usize;
                let two = chars.get(at + 2).and_then(|c| c.to_digit(10)).map(|e| one * 10 + e as usize);
                match two {
                    Some(n) if n >= 1 && n <= groups.len() => {
                        out.push_str(&group(n));
                        at += 3;
                    }
                    _ if one >= 1 && one <= groups.len() => {
                        out.push_str(&group(one));
                        at += 2;
                    }
                    _ => {
                        out.push('$');
                        at += 1;
                    }
                }
            }
            '<' if !matches!(named, Value::Undefined) => match chars[at + 2..].iter().position(|&c| c == '>') {
                Some(close) => {
                    let name: String = chars[at + 2..at + 2 + close].iter().collect();
                    if let Value::Object(o) = named
                        && let Some(Slot::Data { value: Value::String(s), .. }) = o.borrow().own(&name)
                    {
                        out.push_str(s);
                    }
                    at += 3 + close;
                }
                None => {
                    out.push('$');
                    at += 1;
                }
            },
            _ => {
                out.push('$');
                at += 1;
            }
        }
    }
    out
}

fn regex_replace(interp: &mut Interp, input: &Rc<str>, object: &Obj, regex: &Regex, replacement: &Value) -> Thrown<Value> {
    let text = Text::new(input);
    let matches = if regex.flags.global {
        interp.put(&Value::Object(object.clone()), "lastIndex", Value::Number(0.0))?;
        all_matches(interp, regex, &text)?
    } else {
        regexp_next(interp, object, regex, &text)?.into_iter().collect()
    };
    let template = if replacement.is_callable() { None } else { Some(interp.to_string(replacement)?) };
    let mut out = String::new();
    let mut last = 0;
    for m in &matches {
        out.push_str(&text.slice(last, m.start));
        let matched = text.slice(m.start, m.end);
        let groups = captures(&text, m);
        let named = named_groups(interp, regex, &text, m);
        let with = match &template {
            Some(template) => expand(template, &matched, &groups, &named, &text.slice(0, m.start), &text.slice(m.end, text.chars.len())),
            None => {
                let mut call_args = vec![Value::string(matched)];
                call_args.extend(groups);
                call_args.push(Value::Number(text.unit(m.start) as f64));
                call_args.push(Value::String(input.clone()));
                if !matches!(named, Value::Undefined) {
                    call_args.push(named);
                }
                let result = interp.call(replacement, Value::Undefined, call_args)?;
                String::from(&*interp.to_string(&result)?)
            }
        };
        out.push_str(&with);
        last = m.end;
    }
    out.push_str(&text.slice(last, text.chars.len()));
    Ok(Value::string(out))
}

/// `split` by a regular expression: the pieces between matches, with each
/// match's groups between them.
fn regex_split(interp: &Interp, input: &str, regex: &Regex) -> Thrown<Vec<Value>> {
    let text = Text::new(input);
    if text.chars.is_empty() {
        let matched = regex.find_at(&text.chars, 0).map_err(|e| interp.error("RangeError", e))?;
        return Ok(if matched.is_some() { Vec::new() } else { vec![Value::str("")] });
    }
    let mut pieces = Vec::new();
    let (mut last, mut search) = (0, 0);
    while search < text.chars.len() {
        let Some(m) = regex.find_at(&text.chars, search).map_err(|e| interp.error("RangeError", e))? else { break };
        if m.start >= text.chars.len() {
            break;
        }
        if m.end == m.start && m.start == last {
            search = m.start + 1;
            continue;
        }
        pieces.push(Value::string(text.slice(last, m.start)));
        pieces.extend(captures(&text, &m));
        last = m.end;
        search = if m.end == m.start { m.end + 1 } else { m.end };
    }
    pieces.push(Value::string(text.slice(last, text.chars.len())));
    Ok(pieces)
}

fn install_regexp(interp: &mut Interp, string_proto: &Obj) {
    let proto = interp.protos.regexp.clone();
    constructor(interp, "RegExp", 2, |i, _, a| {
        let (source, flags) = match (as_regexp(&arg(a, 0)), arg(a, 0)) {
            (Some((_, regex)), _) => (Rc::from(regex.source.as_str()), Rc::from(regex.flags.text().as_str())),
            (None, Value::Undefined) => (Rc::from("(?:)"), Rc::from("")),
            (None, pattern) => (i.to_string(&pattern)?, Rc::from("")),
        };
        let flags = match arg(a, 1) {
            Value::Undefined => flags,
            f => i.to_string(&f)?,
        };
        let regex = Regex::new(&source, &flags).map_err(|e| i.error("SyntaxError", e))?;
        Ok(Value::Object(i.make_regexp(Rc::new(regex))))
    }, &proto);
    method(interp, &proto, "exec", 1, |i, this, a| {
        let (object, regex) = this_regexp(i, this)?;
        let input = i.to_string(&arg(a, 0))?;
        let text = Text::new(&input);
        Ok(match regexp_next(i, &object, &regex, &text)? {
            Some(m) => match_result(i, &regex, &text, &input, &m),
            None => Value::Null,
        })
    });
    method(interp, &proto, "test", 1, |i, this, a| {
        let (object, regex) = this_regexp(i, this)?;
        let input = i.to_string(&arg(a, 0))?;
        Ok(Value::Bool(regexp_next(i, &object, &regex, &Text::new(&input))?.is_some()))
    });
    method(interp, &proto, "toString", 0, |i, this, _| {
        let (_, regex) = this_regexp(i, this)?;
        Ok(Value::string(format!("/{}/{}", regex.source, regex.flags.text())))
    });
    let getters: [(&str, Native); 9] = [
        ("source", |i, t, _| Ok(Value::str(&this_regexp(i, t)?.1.source))),
        ("flags", |i, t, _| Ok(Value::string(this_regexp(i, t)?.1.flags.text()))),
        ("global", |i, t, _| Ok(Value::Bool(this_regexp(i, t)?.1.flags.global))),
        ("ignoreCase", |i, t, _| Ok(Value::Bool(this_regexp(i, t)?.1.flags.ignore_case))),
        ("multiline", |i, t, _| Ok(Value::Bool(this_regexp(i, t)?.1.flags.multiline))),
        ("dotAll", |i, t, _| Ok(Value::Bool(this_regexp(i, t)?.1.flags.dot_all))),
        ("unicode", |i, t, _| Ok(Value::Bool(this_regexp(i, t)?.1.flags.unicode))),
        ("sticky", |i, t, _| Ok(Value::Bool(this_regexp(i, t)?.1.flags.sticky))),
        ("hasIndices", |i, t, _| Ok(Value::Bool(this_regexp(i, t)?.1.flags.indices))),
    ];
    for (name, f) in getters {
        getter(interp, &proto, name, f);
    }

    method(interp, string_proto, "match", 1, |i, this, a| {
        let input = this_string(i, this)?;
        let (object, regex) = regexp_from(i, &arg(a, 0), "")?;
        let text = Text::new(&input);
        if !regex.flags.global {
            return Ok(match regexp_next(i, &object, &regex, &text)? {
                Some(m) => match_result(i, &regex, &text, &input, &m),
                None => Value::Null,
            });
        }
        i.put(&Value::Object(object.clone()), "lastIndex", Value::Number(0.0))?;
        let found: Vec<Value> = all_matches(i, &regex, &text)?.iter().map(|m| Value::string(text.slice(m.start, m.end))).collect();
        Ok(if found.is_empty() { Value::Null } else { i.array(found) })
    });
    method(interp, string_proto, "matchAll", 1, |i, this, a| {
        let input = this_string(i, this)?;
        let (_, regex) = regexp_from(i, &arg(a, 0), "g")?;
        if !regex.flags.global {
            return i.throw("TypeError", "String.prototype.matchAll called with a non-global RegExp argument");
        }
        let text = Text::new(&input);
        let results = all_matches(i, &regex, &text)?.iter().map(|m| match_result(i, &regex, &text, &input, m)).collect();
        Ok(i.array(results))
    });
    method(interp, string_proto, "search", 1, |i, this, a| {
        let input = this_string(i, this)?;
        let (_, regex) = regexp_from(i, &arg(a, 0), "")?;
        let text = Text::new(&input);
        let found = regex.find_at(&text.chars, 0).map_err(|e| i.error("RangeError", e))?;
        Ok(Value::Number(found.map_or(-1.0, |m| text.unit(m.start) as f64)))
    });
}
