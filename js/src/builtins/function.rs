//! Function: `new Function(...)`, and Function.prototype's `call`,
//! `apply`, `bind`, `toString` and `[Symbol.hasInstance]`.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{arg, method, method_sym};
use crate::bytecode;
use crate::interp::{Interp, Thrown};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

/// `new Function(a, b, body)` (and the generator and async kinds).
pub fn make_function(interp: &mut Interp, args: &[Value], prefix: &str) -> Thrown<Value> {
    let mut params = Vec::new();
    for a in args.iter().take(args.len().saturating_sub(1)) {
        params.push(String::from(interp.to_string(a)?.as_str()));
    }
    let body = match args.last() {
        Some(b) => String::from(interp.to_string(b)?.as_str()),
        None => String::new(),
    };
    let source = format!("({prefix} anonymous({}\n) {{\n{body}\n}})", params.join(","));
    interp.run_script(&source, "")
}

/// A function's text, as `toString` gives it.
pub fn function_text(interp: &mut Interp, f: &Obj) -> String {
    let b = f.borrow();
    match &b.kind {
        Kind::Function(Func::Script(c)) => {
            let builtin = c.code.source.as_ref().is_some_and(|s| s.name.as_str() == "<builtins>");
            if !builtin && let Some(text) = c.code.text() {
                return String::from(text);
            }
            format!("function {}() {{ [native code] }}", c.code.name)
        }
        Kind::Function(_) => {
            drop(b);
            let name = match interp.get(&Value::Object(f.clone()), "name") {
                Ok(Value::String(s)) => s,
                _ => JsStr::empty(),
            };
            format!("function {name}() {{ [native code] }}")
        }
        _ => String::from("function () { [native code] }"),
    }
}

pub fn install(interp: &mut Interp) {
    let proto = interp.protos.function.clone();
    Interp::name_function(&proto, JsStr::empty(), 0);
    let ctor = super::constructor(interp, "Function", 1, |i, _, a| make_function(i, a, "function"), &proto);
    let _ = ctor;

    // call and apply: the VM calls through them without recursion; these
    // are for when native code calls them.
    let call = method(interp, &proto, "call", 1, |i, this, a| {
        let new_this = arg(a, 0);
        let rest = a.get(1..).unwrap_or(&[]);
        i.call_function(this, new_this, rest)
    });
    let apply = method(interp, &proto, "apply", 2, |i, this, a| {
        let list = match arg(a, 1) {
            Value::Undefined | Value::Null => Vec::new(),
            v => i.list_from_array_like(&v)?,
        };
        i.call_function(this, arg(a, 0), &list)
    });
    interp.intrinsics.function_call = call;
    interp.intrinsics.function_apply = apply;
    method(interp, &proto, "bind", 1, |i, this, a| {
        let Value::Object(target) = this else { return i.type_error("Bind must be called on a function") };
        if !target.is_callable() {
            return i.type_error("Bind must be called on a function");
        }
        let bound_this = arg(a, 0);
        let args: Vec<Value> = a.get(1..).map(<[Value]>::to_vec).unwrap_or_default();
        let length = match i.get(this, "length")? {
            Value::Number(n) => (n - args.len() as f64).max(0.0),
            _ => 0.0,
        };
        let name = match i.get(this, "name")? {
            Value::String(s) => s,
            _ => JsStr::empty(),
        };
        let proto = i.get_prototype_of(target)?;
        let bound = Obj::new(proto, Kind::Function(Func::Bound(Box::new(Bound { target: target.clone(), this: bound_this, args }))));
        {
            let mut b = bound.borrow_mut();
            b.define_own(PropKey::Str(JsStr::new("length")), Value::Number(length), shape::CONFIGURABLE);
            b.define_own(PropKey::Str(JsStr::new("name")), Value::string(format!("bound {name}")), shape::CONFIGURABLE);
        }
        i.gc_track(&bound);
        Ok(Value::Object(bound))
    });
    method(interp, &proto, "toString", 0, |i, this, _| match this {
        Value::Object(o) if o.is_callable() => Ok(Value::string(function_text(i, o))),
        _ => i.type_error("Function.prototype.toString requires that 'this' be a Function"),
    });
    let has_instance = interp.sym.has_instance.clone();
    let f = method_sym(interp, &proto, &has_instance, "[Symbol.hasInstance]", 1, |i, this, a| Ok(Value::Bool(i.ordinary_has_instance(this, &arg(a, 0))?)));
    proto.define_key(PropKey::Sym(has_instance), Value::Object(f), 0);
    // `caller` and `arguments` throw on functions (strict semantics).
    let thrower = Value::Object(interp.intrinsics.throw_type_error.clone());
    for name in ["caller", "arguments"] {
        interp.define_accessor_key(&proto, PropKey::Str(JsStr::new(name)), Some(thrower.clone()), Some(thrower.clone()), false);
    }

    // The constructors of generator and async functions.
    let gen_fn_proto = interp.protos.generator_function.clone();
    let gen_fn = interp.native("GeneratorFunction", 1, |i, _, a| make_function(i, a, "function*"));
    super::setup_constructor(interp, &gen_fn, &gen_fn_proto, "GeneratorFunction");
    gen_fn.borrow_mut().proto = Some(interp.intrinsics_function_ctor());
    gen_fn_proto.define_key(PropKey::Str(JsStr::new("prototype")), Value::Object(interp.protos.generator.clone()), shape::CONFIGURABLE);
    gen_fn_proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("GeneratorFunction"), shape::CONFIGURABLE);
    interp.protos.generator.define_key(PropKey::Str(JsStr::new("constructor")), Value::Object(gen_fn_proto.clone()), shape::CONFIGURABLE);

    let async_fn_proto = interp.protos.async_function.clone();
    let async_fn = interp.native("AsyncFunction", 1, |i, _, a| make_function(i, a, "async function"));
    super::setup_constructor(interp, &async_fn, &async_fn_proto, "AsyncFunction");
    async_fn_proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("AsyncFunction"), shape::CONFIGURABLE);

    let async_gen_fn_proto = interp.protos.async_generator_function.clone();
    let async_gen_fn = interp.native("AsyncGeneratorFunction", 1, |i, _, a| make_function(i, a, "async function*"));
    super::setup_constructor(interp, &async_gen_fn, &async_gen_fn_proto, "AsyncGeneratorFunction");
    async_gen_fn_proto.define_key(PropKey::Str(JsStr::new("prototype")), Value::Object(interp.protos.async_generator.clone()), shape::CONFIGURABLE);
    async_gen_fn_proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("AsyncGeneratorFunction"), shape::CONFIGURABLE);
    interp.protos.async_generator.define_key(PropKey::Str(JsStr::new("constructor")), Value::Object(async_gen_fn_proto.clone()), shape::CONFIGURABLE);
    let _ = bytecode::STRICT;
}

impl Interp {
    pub(crate) fn intrinsics_function_ctor(&self) -> Obj {
        match self.protos.function.borrow().props.find_str("constructor") {
            Some((slot, _)) => match self.protos.function.borrow().props.value(slot) {
                Value::Object(o) => o.clone(),
                _ => self.protos.function.clone(),
            },
            None => self.protos.function.clone(),
        }
    }
}
