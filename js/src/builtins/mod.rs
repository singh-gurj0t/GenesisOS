//! The language's built-in objects: Object, Function, Array, String,
//! Number, Math, JSON, RegExp, Symbol, Map, Set, WeakMap, WeakRef, Proxy,
//! Reflect, typed arrays, BigInt, Date, Intl, the errors, iterators and
//! generators, and the global functions. Most are native (Rust); the
//! array methods that call back into scripts (`map`, `forEach`, `sort`...)
//! are written in JavaScript ([`prelude.js`](prelude.js)), so the calls
//! they make don't nest on the program's stack. The common ones first try
//! a native loop (`array::prelude_loops`), which nests once per loop and
//! declines when calls are nested deep already.

use alloc::string::String;
use alloc::vec::Vec;

use crate::interp::{Interp, Thrown};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

pub mod array;
pub mod bigint;
pub mod collections;
pub mod date;
pub mod error;
pub mod function;
pub mod generator;
pub mod global;
pub mod inspect;
pub mod intl;
pub mod iter;
pub mod json;
pub mod math;
pub mod number;
pub mod object;
pub mod proxy;
pub mod regexp;
pub mod string;
pub mod symbol;
pub mod typed;

pub fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Undefined)
}

/// A method: writable, configurable, not listed.
pub fn method(interp: &Interp, target: &Obj, name: &str, length: usize, f: Native) -> Obj {
    let function = interp.native(name, length, f);
    target.define_key(PropKey::from_str(name), Value::Object(function.clone()), shape::HIDDEN);
    function
}

/// A method keyed by a symbol (named "[Symbol.iterator]" and the like).
pub fn method_sym(interp: &Interp, target: &Obj, sym: &Sym, name: &str, length: usize, f: Native) -> Obj {
    let function = interp.native(name, length, f);
    target.define_key(PropKey::Sym(sym.clone()), Value::Object(function.clone()), shape::HIDDEN);
    function
}

/// A getter (configurable, not listed).
pub fn getter(interp: &Interp, target: &Obj, name: &str, f: Native) {
    let function = interp.native(&alloc::format!("get {name}"), 0, f);
    interp.define_accessor_key(target, PropKey::from_str(name), Some(Value::Object(function)), None, false);
}

/// A property that never changes (Math.PI, Number.MAX_VALUE...).
pub fn constant(target: &Obj, name: &str, value: Value) {
    target.define_key(PropKey::from_str(name), value, 0);
}

/// Links a constructor and its prototype.
pub fn setup_constructor(interp: &Interp, ctor: &Obj, proto: &Obj, _name: &str) {
    let _ = interp;
    ctor.define_key(PropKey::Str(JsStr::new("prototype")), Value::Object(proto.clone()), 0);
    proto.define_key(PropKey::Str(JsStr::new("constructor")), Value::Object(ctor.clone()), shape::HIDDEN);
    ctor.borrow_mut().flags |= IS_CONSTRUCTOR;
}

/// A native constructor, its prototype linked, made a global.
pub fn constructor(interp: &Interp, name: &str, length: usize, f: Native, proto: &Obj) -> Obj {
    let ctor = interp.native(name, length, f);
    setup_constructor(interp, &ctor, proto, name);
    interp.global.define_key(PropKey::from_str(name), Value::Object(ctor.clone()), shape::HIDDEN);
    ctor
}

/// `this` as an object of the kind `check` accepts, else a TypeError
/// naming the method.
pub fn this_kind<T>(interp: &Interp, this: &Value, what: &str, check: impl Fn(&Kind) -> Option<T>) -> Thrown<T> {
    if let Value::Object(o) = this
        && let Some(t) = check(&o.borrow().kind)
    {
        return Ok(t);
    }
    interp.type_error(alloc::format!("{what} called on incompatible receiver"))
}

/// Relative index: negative counts from the end, clamped to 0..=length.
pub fn relative(interp: &mut Interp, value: &Value, length: usize, default: usize) -> Thrown<usize> {
    if value.is_undefined() {
        return Ok(default);
    }
    let n = interp.to_integer(value)?;
    Ok(if n < 0.0 { (length as f64 + n).max(0.0) as usize } else { n.min(length as f64) as usize })
}

pub fn install(interp: &mut Interp) {
    symbol::install(interp);
    object::install(interp);
    function::install(interp);
    error::install(interp);
    array::install(interp);
    string::install(interp);
    number::install(interp);
    math::install(interp);
    json::install(interp);
    regexp::install(interp);
    collections::install(interp);
    iter::install(interp);
    generator::install(interp);
    proxy::install(interp);
    typed::install(interp);
    bigint::install(interp);
    date::install(interp);
    intl::install(interp);
    global::install(interp);
    crate::promise::install(interp);
    run_prelude(interp);
}

/// The built-ins written in JavaScript.
const PRELUDE: &str = include_str!("prelude.js");

fn run_prelude(interp: &mut Interp) {
    // The prelude is a function given the engine's internal helpers.
    let helpers = interp.object();
    let defs: [(&str, usize, Native); 6] = [
        ("define", 3, |i, _, a| {
            // define(object, name, function): a hidden method.
            if let (Value::Object(o), Value::Object(f)) = (arg(a, 0), arg(a, 2)) {
                let key = i.to_property_key(&arg(a, 1))?;
                if let Kind::Function(Func::Script(c)) = &f.borrow().kind {
                    let _ = c;
                }
                o.define_key(key, Value::Object(f), shape::HIDDEN);
            }
            Ok(Value::Undefined)
        }),
        ("toLength", 1, |i, _, a| Ok(Value::Number(i.to_length(&arg(a, 0))? as f64))),
        ("toInteger", 1, |i, _, a| Ok(Value::Number(i.to_integer(&arg(a, 0))?))),
        ("isConstructor", 1, |i, _, a| Ok(Value::Bool(i.is_constructor(&arg(a, 0))))),
        ("sortDefault", 1, |i, _, a| {
            // The default sort: by string, undefined last.
            array::sort_default(i, &arg(a, 0))?;
            Ok(arg(a, 0))
        }),
        ("typeError", 1, |i, _, a| {
            let text = i.to_string(&arg(a, 0))?;
            i.type_error(String::from(text.as_str()))
        }),
    ];
    for (name, length, f) in defs {
        method(interp, &helpers, name, length, f);
    }
    array::prelude_loops(interp, &helpers);
    let species = interp.native("arraySpeciesCreate", 2, |i, _, a| array::species_create(i, &arg(a, 0), &arg(a, 1)));
    helpers.define("arraySpeciesCreate", Value::Object(species), false);
    match interp.run_script(PRELUDE, "<builtins>") {
        Ok(f) => {
            let global = Value::Object(interp.global.clone());
            if let Err(e) = interp.call(&f, global, Vec::from([Value::Object(helpers)])) {
                let text = interp.describe(&e);
                (interp.print)(&alloc::format!("builtins failed: {text}"));
            }
        }
        Err(e) => {
            let text = interp.describe(&e);
            (interp.print)(&alloc::format!("builtins failed to compile: {text}"));
        }
    }
}
