//! Error and its kinds (TypeError, RangeError...), AggregateError, and
//! `stack`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::{arg, method};
use crate::interp::{Interp, Thrown};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

const KINDS: [&str; 7] = ["EvalError", "RangeError", "ReferenceError", "SyntaxError", "TypeError", "URIError", "AggregateError"];

/// Sets up an error made by `new Error(message, options)` (or a call).
fn init_error(interp: &mut Interp, this: &Value, message: &Value, options: &Value, fallback_proto: Obj) -> Thrown<Value> {
    let error = match this {
        Value::Object(o) if !interp.new_target.is_undefined() => o.clone(),
        _ => Obj::new(Some(fallback_proto), Kind::Plain),
    };
    error.borrow_mut().kind = Kind::Error;
    if !message.is_undefined() {
        let text = interp.to_string(message)?;
        error.define_key(PropKey::Str(JsStr::new("message")), Value::String(text), shape::HIDDEN);
    }
    if let Value::Object(opts) = options
        && interp.has_key(opts, &PropKey::Str(JsStr::new("cause")))?
    {
        let cause = interp.get(options, "cause")?;
        error.define_key(PropKey::Str(JsStr::new("cause")), cause, shape::HIDDEN);
    }
    // A stack, as engines give one: the message, and where it was made.
    let name = match interp.get(&Value::Object(error.clone()), "name")? {
        Value::String(s) => s,
        _ => JsStr::new("Error"),
    };
    let msg = match interp.get(&Value::Object(error.clone()), "message")? {
        Value::String(s) => s,
        _ => JsStr::empty(),
    };
    let _ = (name, msg);
    // The trace now; its first line ("Name: message") when `stack` is read,
    // as engines do (a subclass may set its name after super()).
    let trace = interp.stack_trace();
    error.define_key(PropKey::Sym(interp.intrinsics.trace_key.clone()), Value::string(trace), 0);
    Ok(Value::Object(error))
}

impl Interp {
    /// "\n    at f (file:3)" for each script frame, innermost first.
    pub fn stack_trace(&self) -> String {
        let mut out = String::new();
        for f in self.frames.iter().rev().take(10) {
            let name = f.code.name.as_str();
            let file = f.code.source.as_ref().map(|s| s.name.as_str()).unwrap_or("");
            if file == "<builtins>" {
                continue;
            }
            let line = f.code.line_at(f.pc.saturating_sub(1));
            let file = if file.is_empty() { "<anonymous>" } else { file };
            if name.is_empty() {
                out.push_str(&format!("\n    at {file}:{line}"));
            } else {
                out.push_str(&format!("\n    at {name} ({file}:{line})"));
            }
        }
        if out.is_empty() {
            out.push_str("\n    at <anonymous>");
        }
        out
    }
}

pub fn install(interp: &mut Interp) {
    let proto = interp.protos.error.clone();
    let ctor = super::constructor(interp, "Error", 1, |i, this, a| init_error(i, this, &arg(a, 0), &arg(a, 1), i.protos.error.clone()), &proto);
    proto.define("name", Value::str("Error"), false);
    proto.define("message", Value::str(""), false);
    method(interp, &proto, "toString", 0, |i, this, _| {
        if !this.is_object() {
            return i.type_error("Error.prototype.toString called on non-object");
        }
        let name = match i.get(this, "name")? {
            Value::Undefined => JsStr::new("Error"),
            v => i.to_string(&v)?,
        };
        let message = match i.get(this, "message")? {
            Value::Undefined => JsStr::empty(),
            v => i.to_string(&v)?,
        };
        Ok(Value::string(match (name.is_empty(), message.is_empty()) {
            (_, true) => String::from(name.as_str()),
            (true, false) => String::from(message.as_str()),
            _ => format!("{name}: {message}"),
        }))
    });
    let stack_get = interp.native("get stack", 0, |i, this, _| {
        let Value::Object(o) = this else { return Ok(Value::Undefined) };
        let trace = match o.borrow().own_key(&PropKey::Sym(i.intrinsics.trace_key.clone())) {
            Some(Slot::Data { value: Value::String(t), .. }) => t,
            _ => return Ok(Value::Undefined),
        };
        let name = match i.get(this, "name")? {
            Value::Undefined => JsStr::new("Error"),
            v => i.to_string(&v)?,
        };
        let msg = match i.get(this, "message")? {
            Value::Undefined => JsStr::empty(),
            v => i.to_string(&v)?,
        };
        let head = if msg.is_empty() { String::from(name.as_str()) } else { format!("{name}: {msg}") };
        Ok(Value::string(format!("{head}{trace}")))
    });
    let stack_set = interp.native("set stack", 1, |i, this, a| {
        if let Value::Object(o) = this {
            o.define_key(PropKey::Str(JsStr::new("stack")), arg(a, 0), shape::DEFAULT & !shape::ENUMERABLE);
        }
        let _ = i;
        Ok(Value::Undefined)
    });
    interp.define_accessor_key(&proto, PropKey::Str(JsStr::new("stack")), Some(Value::Object(stack_get)), Some(Value::Object(stack_set)), false);
    method(interp, &ctor, "captureStackTrace", 1, |i, _, a| {
        if let Value::Object(o) = arg(a, 0) {
            let head = match i.get(&arg(a, 0), "name") {
                Ok(Value::String(s)) => s,
                _ => JsStr::new("Error"),
            };
            let trace = i.stack_trace();
            o.define_key(PropKey::Str(JsStr::new("stack")), Value::string(format!("{head}{trace}")), shape::HIDDEN);
        }
        Ok(Value::Undefined)
    });
    ctor.define("stackTraceLimit", Value::Number(10.0), true);

    for kind in KINDS {
        let kind_proto = Obj::new(Some(proto.clone()), Kind::Plain);
        let f: Native = match kind {
            "EvalError" => |i, this, a| init_error(i, this, &arg(a, 0), &arg(a, 1), i.error_proto("EvalError")),
            "RangeError" => |i, this, a| init_error(i, this, &arg(a, 0), &arg(a, 1), i.error_proto("RangeError")),
            "ReferenceError" => |i, this, a| init_error(i, this, &arg(a, 0), &arg(a, 1), i.error_proto("ReferenceError")),
            "SyntaxError" => |i, this, a| init_error(i, this, &arg(a, 0), &arg(a, 1), i.error_proto("SyntaxError")),
            "TypeError" => |i, this, a| init_error(i, this, &arg(a, 0), &arg(a, 1), i.error_proto("TypeError")),
            "URIError" => |i, this, a| init_error(i, this, &arg(a, 0), &arg(a, 1), i.error_proto("URIError")),
            _ => |i, this, a| {
                let error = init_error(i, this, &arg(a, 1), &arg(a, 2), i.error_proto("AggregateError"))?;
                let errors = i.iterate(&arg(a, 0))?;
                let list = i.array(errors);
                if let Value::Object(o) = &error {
                    o.define("errors", list, false);
                }
                Ok(error)
            },
        };
        let length = if kind == "AggregateError" { 2 } else { 1 };
        let kind_ctor = super::constructor(interp, kind, length, f, &kind_proto);
        // Each kind's constructor inherits from Error.
        kind_ctor.borrow_mut().proto = Some(ctor.clone());
        kind_proto.define("name", Value::str(kind), false);
        kind_proto.define("message", Value::str(""), false);
        interp.error_protos.push((kind, kind_proto));
    }
    let _ = Vec::<u8>::new();
}

impl Interp {
    pub(crate) fn error_proto(&self, kind: &str) -> Obj {
        self.error_protos.iter().find(|(k, _)| *k == kind).map_or_else(|| self.protos.error.clone(), |(_, p)| p.clone())
    }
}
