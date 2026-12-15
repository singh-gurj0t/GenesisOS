//! Running a script: walking its tree, with scopes for variables,
//! functions and closures, `this`, `new`, classes (with `extends` and
//! `super`), destructuring, optional chaining, exceptions, and the
//! language's conversion and comparison rules.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::ast::*;
use crate::number;
use crate::parser;
use crate::value::*;

/// How deeply functions may call each other (Genesis's programs have small
/// stacks).
pub const MAX_CALL_DEPTH: usize = 150;

pub type Thrown<T> = Result<T, Value>;

/// How a statement finished.
pub enum Flow {
    Normal,
    Return(Value),
    Break(Option<Name>),
    Continue(Option<Name>),
}

/// The prototypes built-in values get.
pub struct Protos {
    pub object: Obj,
    pub function: Obj,
    pub array: Obj,
    pub string: Obj,
    pub number: Obj,
    pub boolean: Obj,
    pub error: Obj,
    pub map: Obj,
    pub set: Obj,
    pub date: Obj,
    pub regexp: Obj,
    pub promise: Obj,
}

pub struct Interp {
    pub global: Obj,
    pub scope: Scope,
    pub protos: Protos,
    /// The error constructors' prototypes, by name ("TypeError", ...).
    pub error_protos: Vec<(&'static str, Obj)>,
    /// Where `console.log` writes.
    pub print: Box<dyn FnMut(&str)>,
    /// Milliseconds since 1970, for `Date`.
    pub clock: Box<dyn Fn() -> f64>,
    pub random: u64,
    /// The value of the last expression statement (what a console shows).
    pub completion: Value,
    /// The most statements a script may run before it's stopped.
    pub max_steps: u64,
    /// Promise jobs and timers.
    pub queue: crate::promise::Queue,
    /// Waits this many milliseconds, for the next timer (doesn't, unless
    /// the host says how).
    pub wait: Box<dyn FnMut(f64)>,
    /// Timers wait until they're due (the browser runs them as time
    /// passes, with [`Interp::run_ready`]), rather than the loop waiting
    /// for them; `await` still waits.
    pub hold_timers: bool,
    /// The host program's own state, for its native functions (a web
    /// page's tree).
    pub host: Option<Box<dyn core::any::Any>>,
    /// How a console shows the host's objects (`Kind::Host`).
    pub describe_host: Option<fn(&mut Interp, &Value) -> String>,
    steps: u64,
    depth: usize,
}

/// Whether a value counts as true.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0 && !n.is_nan(),
        Value::String(s) => !s.is_empty(),
        Value::Object(_) => true,
    }
}

pub fn type_of(value: &Value) -> &'static str {
    match value {
        Value::Undefined => "undefined",
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Object(_) if value.is_callable() => "function",
        Value::Object(_) => "object",
    }
}

pub fn strict_equals(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Number(x), Value::Number(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Object(x), Value::Object(y)) => x.same(y),
        _ => false,
    }
}

/// `Object.is` and SameValueZero (for includes, Map and Set): like ===, but
/// NaN equals NaN.
pub fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) if x.is_nan() && y.is_nan() => true,
        _ => strict_equals(a, b),
    }
}

/// A string's length in UTF-16 units, as JavaScript counts.
pub fn length16(text: &str) -> usize {
    if text.is_ascii() { text.len() } else { text.chars().map(char::len_utf16).sum() }
}

/// The UTF-16 units `from..to` of `text`, as a string.
pub fn slice16(text: &str, from: usize, to: usize) -> String {
    if text.is_ascii() {
        let to = to.min(text.len());
        return String::from(text.get(from.min(to)..to).unwrap_or(""));
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let to = to.min(units.len());
    String::from_utf16_lossy(&units[from.min(to)..to])
}

fn declare(scope: &Scope, name: &Name, value: Value, constant: bool) {
    let mut data = scope.borrow_mut();
    match data.vars.iter_mut().find(|(n, ..)| n == name) {
        Some(slot) => *slot = (name.clone(), value, constant),
        None => data.vars.push((name.clone(), value, constant)),
    }
}

fn declared_here(scope: &Scope, name: &str) -> bool {
    scope.borrow().vars.iter().any(|(n, ..)| &**n == name)
}

/// Whether a block declares anything of its own (and so needs a scope).
fn declares(body: &[Stmt]) -> bool {
    body.iter().any(|s| matches!(s, Stmt::Var(VarKind::Let | VarKind::Const, _) | Stmt::Class(_) | Stmt::Function(_)))
}

/// What a loop does after its body: go on, or stop with this.
fn loop_flow(flow: Flow, labels: &[Name]) -> Option<Flow> {
    match flow {
        Flow::Normal | Flow::Continue(None) => None,
        Flow::Continue(Some(label)) if labels.contains(&label) => None,
        Flow::Break(None) => Some(Flow::Normal),
        Flow::Break(Some(label)) if labels.contains(&label) => Some(Flow::Normal),
        other => Some(other),
    }
}

/// How to name a callee in "... is not a function".
fn callee_name(expr: &Expr) -> String {
    match expr {
        Expr::Ident(name) => String::from(&**name),
        Expr::Member(object, key, _) => match &**key {
            Key::Static(name) => format!("{}.{name}", callee_name(object)),
            Key::Computed(_) => format!("{}[...]", callee_name(object)),
        },
        Expr::This => String::from("this"),
        Expr::Call(callee, ..) => format!("{}(...)", callee_name(callee)),
        _ => String::from("the expression"),
    }
}

/// What reading a property found.
enum Found {
    Value(Value),
    Getter(Value),
    Missing,
}

impl Interp {
    pub fn new() -> Interp {
        let object = Obj::new(None, Kind::Plain);
        let function = Obj::new(Some(object.clone()), Kind::Function(Func::Native(|_, _, _| Ok(Value::Undefined))));
        let make = |kind: Kind| Obj::new(Some(object.clone()), kind);
        let protos = Protos {
            array: make(Kind::Array(Vec::new())),
            string: make(Kind::Boxed(Value::str(""))),
            number: make(Kind::Boxed(Value::Number(0.0))),
            boolean: make(Kind::Boxed(Value::Bool(false))),
            error: make(Kind::Plain),
            map: make(Kind::Plain),
            set: make(Kind::Plain),
            date: make(Kind::Plain),
            regexp: make(Kind::Plain),
            promise: make(Kind::Plain),
            function,
            object,
        };
        let global = Obj::new(Some(protos.object.clone()), Kind::Plain);
        let scope = new_scope(None);
        declare(&scope, &Rc::from("this"), Value::Object(global.clone()), false);
        let mut interp = Interp {
            global,
            scope,
            protos,
            error_protos: Vec::new(),
            print: Box::new(|_| {}),
            clock: Box::new(|| 0.0),
            random: 0x2545_F491_4F6C_DD1D,
            completion: Value::Undefined,
            max_steps: 50_000_000,
            queue: crate::promise::Queue::new(),
            wait: Box::new(|_| {}),
            hold_timers: false,
            host: None,
            describe_host: None,
            steps: 0,
            depth: 0,
        };
        crate::builtins::install(&mut interp);
        crate::promise::install(&mut interp);
        interp
    }

    /// Runs a script. Returns the value of its last expression statement,
    /// or what went wrong ("TypeError: x is not a function").
    pub fn run(&mut self, source: &str) -> Result<Value, String> {
        let program = parser::parse(source).map_err(|e| format!("SyntaxError: {e}"))?;
        let scope = self.scope.clone();
        for name in &program.vars {
            if !declared_here(&scope, name) {
                declare(&scope, name, Value::Undefined, false);
            }
        }
        self.steps = 0;
        self.completion = Value::Undefined;
        let result = match self.exec_body(&program.body, &scope) {
            Ok(_) => Ok(core::mem::replace(&mut self.completion, Value::Undefined)),
            Err(thrown) => Err(self.describe(&thrown)),
        };
        // Then what the script left to do: promise jobs, and timers.
        self.run_event_loop();
        result
    }

    pub fn out_of_steps(&self) -> bool {
        self.steps > self.max_steps
    }

    /// How many statements have run since the count began (each `run`,
    /// or [`Interp::reset_steps`]).
    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// Starts counting statements afresh, for code the host runs itself
    /// (an event handler, say).
    pub fn reset_steps(&mut self) {
        self.steps = 0;
    }

    /// A function made from source: `function (params) { body }`, made in
    /// the global scope (as for an `onclick="..."` attribute).
    pub fn function_from(&mut self, params: &str, body: &str) -> Result<Value, String> {
        let source = format!("(function ({params}) {{
{body}
}})");
        let program = parser::parse(&source).map_err(|e| format!("SyntaxError: {e}"))?;
        let scope = self.scope.clone();
        let saved = core::mem::replace(&mut self.completion, Value::Undefined);
        let result = self.exec_body(&program.body, &scope);
        let function = core::mem::replace(&mut self.completion, saved);
        match result {
            Ok(_) => Ok(function),
            Err(thrown) => Err(self.describe(&thrown)),
        }
    }

    /// A thrown value, for people: "Name: message" for errors.
    pub fn describe(&mut self, value: &Value) -> String {
        if let Value::Object(o) = value
            && matches!(o.borrow().kind, Kind::Error)
        {
            let name = self.get(value, "name").ok().map(|v| self.display(&v)).unwrap_or_default();
            let message = self.get(value, "message").ok().map(|v| self.display(&v)).unwrap_or_default();
            return if message.is_empty() { name } else { format!("{name}: {message}") };
        }
        format!("Uncaught {}", self.display(value))
    }

    /// A value as a console shows it.
    pub fn display(&mut self, value: &Value) -> String {
        crate::builtins::inspect(self, value, 0)
    }

    pub fn error(&self, kind: &str, message: impl Into<String>) -> Value {
        let proto = self.error_protos.iter().find(|(k, _)| *k == kind).map_or_else(|| self.protos.error.clone(), |(_, p)| p.clone());
        let error = Obj::new(Some(proto), Kind::Error);
        error.define("message", Value::string(message.into()), false);
        Value::Object(error)
    }

    pub fn throw<T>(&self, kind: &str, message: impl Into<String>) -> Thrown<T> {
        Err(self.error(kind, message))
    }

    fn tick(&mut self) -> Thrown<()> {
        self.steps += 1;
        if self.steps > self.max_steps {
            return self.throw("RangeError", "the script ran for too long, so it was stopped");
        }
        Ok(())
    }

    // Variables.

    pub fn lookup(&mut self, scope: &Scope, name: &str) -> Thrown<Value> {
        let mut current = Some(scope.clone());
        while let Some(s) = current {
            let data = s.borrow();
            if let Some((_, value, _)) = data.vars.iter().find(|(n, ..)| &**n == name) {
                return Ok(value.clone());
            }
            current = data.parent.clone();
        }
        if self.has_property(&self.global.clone(), name) {
            return self.get(&Value::Object(self.global.clone()), name);
        }
        self.throw("ReferenceError", format!("{name} is not defined"))
    }

    fn assign_var(&mut self, scope: &Scope, name: &Name, value: Value) -> Thrown<()> {
        let mut current = Some(scope.clone());
        while let Some(s) = current {
            let mut data = s.borrow_mut();
            if let Some(slot) = data.vars.iter_mut().find(|(n, ..)| n == name) {
                if slot.2 {
                    drop(data);
                    return self.throw("TypeError", "Assignment to constant variable.");
                }
                slot.1 = value;
                return Ok(());
            }
            current = data.parent.clone();
        }
        let global = Value::Object(self.global.clone());
        self.put(&global, name, value)
    }

    // Properties.

    pub fn has_property(&self, object: &Obj, key: &str) -> bool {
        let mut current = Some(object.clone());
        while let Some(o) = current {
            let b = o.borrow();
            let special = match &b.kind {
                Kind::Array(items) => key == "length" || index_of(key).is_some_and(|i| i < items.len()),
                _ => false,
            };
            if special || b.own(key).is_some() {
                return true;
            }
            current = b.proto.clone();
        }
        false
    }

    pub fn get(&mut self, target: &Value, key: &str) -> Thrown<Value> {
        let proto = match target {
            Value::Object(o) => return self.get_from(o.clone(), key, target),
            Value::String(s) => {
                if key == "length" {
                    return Ok(Value::Number(length16(s) as f64));
                }
                if let Some(i) = index_of(key) {
                    return Ok(if i < length16(s) { Value::string(slice16(s, i, i + 1)) } else { Value::Undefined });
                }
                self.protos.string.clone()
            }
            Value::Number(_) => self.protos.number.clone(),
            Value::Bool(_) => self.protos.boolean.clone(),
            Value::Undefined | Value::Null => {
                let what = if matches!(target, Value::Null) { "null" } else { "undefined" };
                return self.throw("TypeError", format!("Cannot read properties of {what} (reading '{key}')"));
            }
        };
        self.get_from(proto, key, target)
    }

    pub fn get_from(&mut self, object: Obj, key: &str, receiver: &Value) -> Thrown<Value> {
        let mut current = Some(object);
        while let Some(o) = current {
            let found = {
                let b = o.borrow();
                let special = match &b.kind {
                    Kind::Array(items) if key == "length" => Some(Value::Number(items.len() as f64)),
                    Kind::Array(items) => index_of(key).map(|i| items.get(i).cloned().unwrap_or(Value::Undefined)),
                    Kind::Boxed(Value::String(s)) if key == "length" => Some(Value::Number(length16(s) as f64)),
                    _ => None,
                };
                match special {
                    Some(value) => Found::Value(value),
                    None => match b.own(key) {
                        Some(Slot::Data { value, .. }) => Found::Value(value.clone()),
                        Some(Slot::Accessor { get: Some(getter), .. }) => Found::Getter(getter.clone()),
                        Some(Slot::Accessor { get: None, .. }) => Found::Value(Value::Undefined),
                        None => Found::Missing,
                    },
                }
            };
            match found {
                Found::Value(value) => return Ok(value),
                Found::Getter(getter) => return self.call(&getter, receiver.clone(), Vec::new()),
                Found::Missing => {}
            }
            // A function's prototype is made when it's first wanted.
            if key == "prototype" {
                let makes = matches!(&o.borrow().kind, Kind::Function(Func::Script { def, home: None, .. }) if !def.arrow);
                if makes {
                    let prototype = Obj::new(Some(self.protos.object.clone()), Kind::Plain);
                    prototype.define("constructor", Value::Object(o.clone()), false);
                    o.define("prototype", Value::Object(prototype.clone()), false);
                    if let Some((_, Slot::Data { enumerable, .. })) = o.borrow_mut().props.last_mut() {
                        *enumerable = false;
                    }
                    return Ok(Value::Object(prototype));
                }
            }
            current = o.proto();
        }
        Ok(Value::Undefined)
    }

    pub fn put(&mut self, target: &Value, key: &str, value: Value) -> Thrown<()> {
        let Value::Object(o) = target else {
            if target.is_nullish() {
                let what = if matches!(target, Value::Null) { "null" } else { "undefined" };
                return self.throw("TypeError", format!("Cannot set properties of {what} (setting '{key}')"));
            }
            return Ok(());
        };
        {
            let mut b = o.borrow_mut();
            if b.frozen {
                return Ok(());
            }
            if let Kind::Array(items) = &mut b.kind {
                if let Some(i) = index_of(key) {
                    if i >= items.len() {
                        if i > 50_000_000 {
                            drop(b);
                            return self.throw("RangeError", "Invalid array length");
                        }
                        items.resize(i + 1, Value::Undefined);
                    }
                    items[i] = value;
                    return Ok(());
                }
                if key == "length" {
                    let length = match value {
                        Value::Number(n) if n >= 0.0 && n <= 50_000_000.0 && libm::trunc(n) == n => n as usize,
                        _ => {
                            drop(b);
                            return self.throw("RangeError", "Invalid array length");
                        }
                    };
                    items.resize(length, Value::Undefined);
                    return Ok(());
                }
            }
        }
        // A setter here or along the prototypes, or a read-only property.
        let mut current = Some(o.clone());
        while let Some(object) = current {
            let setter = match object.borrow().own(key) {
                Some(Slot::Accessor { set, .. }) => Some(set.clone()),
                Some(Slot::Data { writable: false, .. }) => return Ok(()),
                Some(Slot::Data { .. }) if object.same(o) => break,
                _ => None,
            };
            if let Some(setter) = setter {
                return match setter {
                    Some(setter) => self.call(&setter, target.clone(), vec![value]).map(|_| ()),
                    None => Ok(()),
                };
            }
            current = object.proto();
        }
        o.define(key, value, true);
        Ok(())
    }

    /// Adds a getter or setter to `object`'s property `key`.
    pub fn define_accessor(&self, object: &Obj, key: &str, getter: Option<Value>, setter: Option<Value>, enumerable: bool) {
        let mut b = object.borrow_mut();
        match b.props.iter_mut().find(|(k, _)| &**k == key) {
            Some((_, Slot::Accessor { get, set, .. })) => {
                if getter.is_some() {
                    *get = getter;
                }
                if setter.is_some() {
                    *set = setter;
                }
            }
            Some((_, slot)) => *slot = Slot::Accessor { get: getter, set: setter, enumerable },
            None => b.props.push((Rc::from(key), Slot::Accessor { get: getter, set: setter, enumerable })),
        }
    }

    /// The keys `for...in` and `Object.keys` list: indexes, then the
    /// others in the order they were added (`inherited` adds the
    /// prototypes').
    pub fn keys(&self, value: &Value, inherited: bool) -> Vec<Rc<str>> {
        let mut keys: Vec<Rc<str>> = Vec::new();
        match value {
            Value::String(s) => keys.extend((0..length16(s)).map(|i| Rc::from(number::to_string(i as f64)))),
            Value::Object(o) => {
                let mut current = Some(o.clone());
                while let Some(object) = current {
                    let b = object.borrow();
                    if let Kind::Array(items) = &b.kind {
                        keys.extend((0..items.len()).map(|i| Rc::from(number::to_string(i as f64))));
                    }
                    if let Kind::Boxed(Value::String(s)) = &b.kind {
                        keys.extend((0..length16(s)).map(|i| Rc::from(number::to_string(i as f64))));
                    }
                    for (key, slot) in &b.props {
                        if slot.enumerable() && !keys.contains(key) {
                            keys.push(key.clone());
                        }
                    }
                    current = if inherited { b.proto.clone() } else { None };
                }
            }
            _ => {}
        }
        keys
    }

    /// The things `for...of` and spreading go through.
    pub fn iterate(&mut self, value: &Value) -> Thrown<Vec<Value>> {
        if let Value::String(s) = value {
            return Ok(s.chars().map(|c| Value::string(String::from(c))).collect());
        }
        if let Value::Object(o) = value {
            let items = match &o.borrow().kind {
                Kind::Array(items) => Some(items.clone()),
                Kind::Set(items) => Some(items.clone()),
                Kind::Map(entries) => Some(entries.iter().map(|(k, v)| self.array(vec![k.clone(), v.clone()])).collect()),
                Kind::Boxed(Value::String(s)) => Some(s.chars().map(|c| Value::string(String::from(c))).collect()),
                _ => None,
            };
            if let Some(items) = items {
                return Ok(items);
            }
            // Its own iterator: [Symbol.iterator]() giving next().
            let make = self.get(value, "@@iterator")?;
            if make.is_callable() {
                let iterator = self.call(&make, value.clone(), Vec::new())?;
                let next = self.get(&iterator, "next")?;
                let mut items = Vec::new();
                loop {
                    let step = self.call(&next, iterator.clone(), Vec::new())?;
                    if truthy(&self.get(&step, "done")?) {
                        return Ok(items);
                    }
                    items.push(self.get(&step, "value")?);
                    if items.len() > 10_000_000 {
                        return self.throw("RangeError", "that iterator never ends");
                    }
                }
            }
        }
        let what = self.display(value);
        self.throw("TypeError", format!("{what} is not iterable"))
    }

    /// A RegExp object for a compiled regular expression.
    pub fn make_regexp(&self, regex: Rc<crate::regex::Regex>) -> Obj {
        let object = Obj::new(Some(self.protos.regexp.clone()), Kind::RegExp(regex));
        object.define("lastIndex", Value::Number(0.0), false);
        object
    }

    pub fn array(&self, items: Vec<Value>) -> Value {
        Value::Object(Obj::new(Some(self.protos.array.clone()), Kind::Array(items)))
    }

    pub fn object(&self) -> Obj {
        Obj::new(Some(self.protos.object.clone()), Kind::Plain)
    }

    // Conversions.

    pub fn to_primitive(&mut self, value: &Value, prefer_string: bool) -> Thrown<Value> {
        let Value::Object(o) = value else { return Ok(value.clone()) };
        let prefer_string = prefer_string || matches!(o.borrow().kind, Kind::Date(_));
        let order = if prefer_string { ["toString", "valueOf"] } else { ["valueOf", "toString"] };
        for name in order {
            let method = self.get(value, name)?;
            if method.is_callable() {
                let result = self.call(&method, value.clone(), Vec::new())?;
                if !matches!(result, Value::Object(_)) {
                    return Ok(result);
                }
            }
        }
        self.throw("TypeError", "Cannot convert object to primitive value")
    }

    pub fn to_number(&mut self, value: &Value) -> Thrown<f64> {
        Ok(match value {
            Value::Undefined => f64::NAN,
            Value::Null => 0.0,
            Value::Bool(b) => *b as u8 as f64,
            Value::Number(n) => *n,
            Value::String(s) => number::parse(s),
            Value::Object(_) => {
                let primitive = self.to_primitive(value, false)?;
                return self.to_number(&primitive);
            }
        })
    }

    pub fn to_string(&mut self, value: &Value) -> Thrown<Rc<str>> {
        Ok(match value {
            Value::Undefined => Rc::from("undefined"),
            Value::Null => Rc::from("null"),
            Value::Bool(b) => Rc::from(if *b { "true" } else { "false" }),
            Value::Number(n) => Rc::from(number::to_string(*n)),
            Value::String(s) => s.clone(),
            Value::Object(_) => {
                let primitive = self.to_primitive(value, true)?;
                return self.to_string(&primitive);
            }
        })
    }

    pub fn to_key(&mut self, value: &Value) -> Thrown<Rc<str>> {
        match value {
            Value::String(s) => Ok(s.clone()),
            other => self.to_string(other),
        }
    }

    pub fn loose_equals(&mut self, a: &Value, b: &Value) -> Thrown<bool> {
        Ok(match (a, b) {
            (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => true,
            (Value::Undefined | Value::Null, _) | (_, Value::Undefined | Value::Null) => false,
            (Value::Object(_), Value::Object(_)) => strict_equals(a, b),
            (Value::Object(_), _) => {
                let a = self.to_primitive(a, false)?;
                return self.loose_equals(&a, b);
            }
            (_, Value::Object(_)) => {
                let b = self.to_primitive(b, false)?;
                return self.loose_equals(a, &b);
            }
            (Value::String(x), Value::String(y)) => x == y,
            _ => self.to_number(a)? == self.to_number(b)?,
        })
    }

    /// `a < b`; `None` when either is NaN.
    fn less_than(&mut self, a: &Value, b: &Value) -> Thrown<Option<bool>> {
        let a = self.to_primitive(a, false)?;
        let b = self.to_primitive(b, false)?;
        if let (Value::String(x), Value::String(y)) = (&a, &b) {
            return Ok(Some(x.encode_utf16().lt(y.encode_utf16())));
        }
        let (x, y) = (self.to_number(&a)?, self.to_number(&b)?);
        Ok(if x.is_nan() || y.is_nan() { None } else { Some(x < y) })
    }

    pub fn binary(&mut self, op: &str, a: Value, b: Value) -> Thrown<Value> {
        let numbers = |this: &mut Self, f: fn(f64, f64) -> f64| -> Thrown<Value> { Ok(Value::Number(f(this.to_number(&a)?, this.to_number(&b)?))) };
        let integers = |this: &mut Self, f: fn(i32, u32) -> f64| -> Thrown<Value> {
            let x = number::to_int32(this.to_number(&a)?);
            let y = number::to_int32(this.to_number(&b)?) as u32;
            Ok(Value::Number(f(x, y)))
        };
        Ok(match op {
            "+" => {
                let (x, y) = (self.to_primitive(&a, false)?, self.to_primitive(&b, false)?);
                if matches!(x, Value::String(_)) || matches!(y, Value::String(_)) {
                    let (x, y) = (self.to_string(&x)?, self.to_string(&y)?);
                    let mut joined = String::with_capacity(x.len() + y.len());
                    joined.push_str(&x);
                    joined.push_str(&y);
                    Value::string(joined)
                } else {
                    Value::Number(self.to_number(&x)? + self.to_number(&y)?)
                }
            }
            "-" => numbers(self, |x, y| x - y)?,
            "*" => numbers(self, |x, y| x * y)?,
            "/" => numbers(self, |x, y| x / y)?,
            "%" => numbers(self, libm::fmod)?,
            "**" => numbers(self, |x, y| if y.is_nan() || (x.abs() == 1.0 && y.is_infinite()) { f64::NAN } else { libm::pow(x, y) })?,
            "==" => Value::Bool(self.loose_equals(&a, &b)?),
            "!=" => Value::Bool(!self.loose_equals(&a, &b)?),
            "===" => Value::Bool(strict_equals(&a, &b)),
            "!==" => Value::Bool(!strict_equals(&a, &b)),
            "<" => Value::Bool(self.less_than(&a, &b)? == Some(true)),
            ">" => Value::Bool(self.less_than(&b, &a)? == Some(true)),
            "<=" => Value::Bool(self.less_than(&b, &a)? == Some(false)),
            ">=" => Value::Bool(self.less_than(&a, &b)? == Some(false)),
            "&" => integers(self, |x, y| (x & y as i32) as f64)?,
            "|" => integers(self, |x, y| (x | y as i32) as f64)?,
            "^" => integers(self, |x, y| (x ^ y as i32) as f64)?,
            "<<" => integers(self, |x, y| x.wrapping_shl(y & 31) as f64)?,
            ">>" => integers(self, |x, y| (x >> (y & 31)) as f64)?,
            ">>>" => integers(self, |x, y| ((x as u32) >> (y & 31)) as f64)?,
            "instanceof" => {
                if !b.is_callable() {
                    return self.throw("TypeError", "Right-hand side of 'instanceof' is not callable");
                }
                let Value::Object(prototype) = self.get(&b, "prototype")? else { return Ok(Value::Bool(false)) };
                let mut current = a.as_object().and_then(Obj::proto);
                while let Some(object) = current {
                    if object.same(&prototype) {
                        return Ok(Value::Bool(true));
                    }
                    current = object.proto();
                }
                Value::Bool(false)
            }
            "in" => {
                let Value::Object(object) = &b else { return self.throw("TypeError", "Cannot use 'in' to search a value that isn't an object") };
                let key = self.to_key(&a)?;
                Value::Bool(self.has_property(object, &key))
            }
            other => return self.throw("SyntaxError", format!("unknown operator {other}")),
        })
    }

    // Functions.

    pub fn make_function(&mut self, def: &Rc<Function>, scope: &Scope, home: Option<Obj>) -> Obj {
        let function = Obj::new(Some(self.protos.function.clone()), Kind::Function(Func::Script { def: def.clone(), scope: scope.clone(), this: None, home }));
        function.define("name", Value::str(def.name.as_deref().unwrap_or("")), false);
        function.define("length", Value::Number(def.params.iter().take_while(|(_, d)| d.is_none()).count() as f64), false);
        function
    }

    /// A native function, as built-ins are.
    pub fn native(&self, name: &str, length: usize, f: Native) -> Obj {
        let function = Obj::new(Some(self.protos.function.clone()), Kind::Function(Func::Native(f)));
        function.define("name", Value::str(name), false);
        function.define("length", Value::Number(length as f64), false);
        function
    }

    pub fn call(&mut self, callee: &Value, this: Value, args: Vec<Value>) -> Thrown<Value> {
        let Value::Object(f) = callee else {
            let what = self.display(callee);
            return self.throw("TypeError", format!("{what} is not a function"));
        };
        enum Call {
            Script(Rc<Function>, Scope, Option<Obj>),
            Native(Native),
            Captured(Captured, Vec<Value>),
            Bound(Obj, Value, Vec<Value>),
        }
        let call = match &f.borrow().kind {
            Kind::Function(Func::Script { def, scope, home, .. }) => Call::Script(def.clone(), scope.clone(), home.clone()),
            Kind::Function(Func::Native(native)) => Call::Native(*native),
            Kind::Function(Func::Captured { f, data }) => Call::Captured(*f, data.clone()),
            Kind::Function(Func::Bound { target, this, args }) => Call::Bound(target.clone(), this.clone(), args.clone()),
            Kind::Function(Func::Class { def, .. }) => {
                let name = def.name.as_deref().unwrap_or("anonymous");
                return self.throw("TypeError", format!("Class constructor {name} cannot be invoked without 'new'"));
            }
            _ => return self.throw("TypeError", "that is not a function"),
        };
        match call {
            Call::Native(native) => {
                self.enter()?;
                let result = native(self, &this, &args);
                self.depth -= 1;
                result
            }
            Call::Captured(f, data) => {
                self.enter()?;
                let result = f(self, &data, &this, &args);
                self.depth -= 1;
                result
            }
            Call::Bound(target, bound_this, mut bound) => {
                bound.extend(args);
                self.call(&Value::Object(target), bound_this, bound)
            }
            Call::Script(def, scope, home) => self.call_script(&def, &scope, home, None, this, args),
        }
    }

    fn enter(&mut self) -> Thrown<()> {
        self.depth += 1;
        if self.depth > MAX_CALL_DEPTH {
            self.depth -= 1;
            return self.throw("RangeError", "Maximum call stack size exceeded");
        }
        Ok(())
    }

    /// Runs a function the script wrote. `class` is the class whose
    /// constructor it is, if it's one.
    fn call_script(&mut self, def: &Rc<Function>, closure: &Scope, home: Option<Obj>, class: Option<&Obj>, this: Value, args: Vec<Value>) -> Thrown<Value> {
        self.enter()?;
        let result = self.call_script_inner(def, closure, home, class, this, args);
        self.depth -= 1;
        if !def.is_async {
            return result;
        }
        // An async function gives back a promise of its result.
        let promise = self.new_promise();
        match result {
            Ok(value) => self.resolve_promise(&promise, value),
            Err(thrown) => self.settle(&promise, thrown, true),
        }
        Ok(Value::Object(promise))
    }

    fn call_script_inner(&mut self, def: &Rc<Function>, closure: &Scope, home: Option<Obj>, class: Option<&Obj>, this: Value, args: Vec<Value>) -> Thrown<Value> {
        let scope = new_scope(Some(closure));
        if !def.arrow {
            declare(&scope, &Rc::from("this"), this.clone(), false);
            declare(&scope, &Rc::from("arguments"), self.array(args.clone()), false);
            if let Some(home) = home {
                declare(&scope, &Rc::from("%home"), Value::Object(home), false);
            }
        }
        if let Some(class) = class {
            declare(&scope, &Rc::from("%class"), Value::Object(class.clone()), false);
            // A class that extends nothing sets its fields up first; one
            // that does, once `super(...)` has run.
            if self.class_parent(class).is_none() {
                self.init_fields(class, &this)?;
            }
        }
        for (i, (pattern, default)) in def.params.iter().enumerate() {
            let mut value = args.get(i).cloned().unwrap_or(Value::Undefined);
            if matches!(value, Value::Undefined)
                && let Some(default) = default
            {
                value = self.eval(default, &scope)?;
            }
            self.bind(pattern, value, &scope, Some(false))?;
        }
        if let Some(rest) = &def.rest {
            let rest_values = args.get(def.params.len()..).map(<[Value]>::to_vec).unwrap_or_default();
            let array = self.array(rest_values);
            self.bind(rest, array, &scope, Some(false))?;
        }
        for name in &def.vars {
            if !declared_here(&scope, name) {
                declare(&scope, name, Value::Undefined, false);
            }
        }
        match self.exec_body(&def.body, &scope)? {
            Flow::Return(value) => Ok(value),
            _ => Ok(Value::Undefined),
        }
    }

    fn class_parent(&self, class: &Obj) -> Option<Obj> {
        match &class.borrow().kind {
            Kind::Function(Func::Class { parent, .. }) => parent.clone(),
            _ => None,
        }
    }

    /// `new callee(...args)`.
    pub fn construct(&mut self, callee: &Value, args: Vec<Value>) -> Thrown<Value> {
        let constructible = match callee.as_object().map(|o| o.borrow()) {
            Some(b) => match &b.kind {
                Kind::Function(Func::Script { def, home, .. }) => !def.arrow && !def.is_async && home.is_none(),
                Kind::Function(Func::Class { .. } | Func::Native(_) | Func::Bound { .. }) => true,
                _ => false,
            },
            None => false,
        };
        if !constructible {
            let what = self.display(callee);
            return self.throw("TypeError", format!("{what} is not a constructor"));
        }
        let f = callee.as_object().unwrap().clone();
        let bound = match &f.borrow().kind {
            Kind::Function(Func::Bound { target, args, .. }) => Some((target.clone(), args.clone())),
            _ => None,
        };
        if let Some((target, mut bound_args)) = bound {
            bound_args.extend(args);
            return self.construct(&Value::Object(target), bound_args);
        }
        let prototype = match self.get(callee, "prototype")? {
            Value::Object(p) => p,
            _ => self.protos.object.clone(),
        };
        let this = Value::Object(Obj::new(Some(prototype), Kind::Plain));
        let result = self.construct_into(&f, this.clone(), args)?;
        Ok(if matches!(result, Value::Object(_)) { result } else { this })
    }

    /// Runs constructor `f` on an object that's already made (`new`, or
    /// `super(...)` in a class that extends another).
    fn construct_into(&mut self, f: &Obj, this: Value, args: Vec<Value>) -> Thrown<Value> {
        enum Construct {
            Script(Rc<Function>, Scope),
            Native(Native),
            Class(Rc<Class>, Scope, Option<Obj>),
            Bound(Obj, Vec<Value>),
        }
        let what = match &f.borrow().kind {
            Kind::Function(Func::Script { def, scope, .. }) => Construct::Script(def.clone(), scope.clone()),
            Kind::Function(Func::Native(native)) => Construct::Native(*native),
            Kind::Function(Func::Class { def, scope, parent, .. }) => Construct::Class(def.clone(), scope.clone(), parent.clone()),
            Kind::Function(Func::Bound { target, args, .. }) => Construct::Bound(target.clone(), args.clone()),
            _ => return self.throw("TypeError", "that is not a constructor"),
        };
        match what {
            Construct::Script(def, scope) => self.call_script(&def, &scope, None, None, this, args),
            Construct::Native(native) => native(self, &this, &args),
            Construct::Bound(target, mut bound) => {
                bound.extend(args);
                self.construct_into(&target, this, bound)
            }
            Construct::Class(def, scope, parent) => match &def.constructor {
                Some(constructor) => {
                    let home = match &f.borrow().kind {
                        Kind::Function(Func::Class { prototype, .. }) => Some(prototype.clone()),
                        _ => None,
                    };
                    self.call_script(constructor, &scope, home, Some(f), this, args)
                }
                None => {
                    if let Some(parent) = parent {
                        self.construct_into(&parent, this.clone(), args)?;
                    }
                    self.init_fields(f, &this)?;
                    Ok(Value::Undefined)
                }
            },
        }
    }

    /// A class's instance fields, set up on `this`.
    fn init_fields(&mut self, class: &Obj, this: &Value) -> Thrown<()> {
        let (def, scope, prototype) = match &class.borrow().kind {
            Kind::Function(Func::Class { def, scope, prototype, .. }) => (def.clone(), scope.clone(), prototype.clone()),
            _ => return Ok(()),
        };
        if def.fields.iter().all(|(is_static, ..)| *is_static) {
            return Ok(());
        }
        let field_scope = new_scope(Some(&scope));
        declare(&field_scope, &Rc::from("this"), this.clone(), false);
        declare(&field_scope, &Rc::from("%home"), Value::Object(prototype), false);
        for (is_static, key, value) in &def.fields {
            if *is_static {
                continue;
            }
            let key = self.prop_key(key, &field_scope)?;
            let value = match value {
                Some(e) => self.eval(e, &field_scope)?,
                None => Value::Undefined,
            };
            if let Value::Object(o) = this {
                o.define(&key, value, true);
            }
        }
        Ok(())
    }

    fn make_class(&mut self, def: &Rc<Class>, scope: &Scope) -> Thrown<Value> {
        let parent = match &def.extends {
            Some(e) => match self.eval(e, scope)? {
                Value::Null => None,
                v @ Value::Object(_) if v.is_callable() => v.as_object().cloned(),
                _ => return self.throw("TypeError", "Class extends value is not a constructor or null"),
            },
            None => None,
        };
        let prototype_parent = match (&def.extends, &parent) {
            (None, _) => Some(self.protos.object.clone()),
            (Some(_), None) => None,
            (Some(_), Some(p)) => match self.get(&Value::Object(p.clone()), "prototype")? {
                Value::Object(pp) => Some(pp),
                Value::Null => None,
                _ => return self.throw("TypeError", "Class extends value does not have a valid prototype"),
            },
        };
        let prototype = Obj::new(prototype_parent, Kind::Plain);
        let class_scope = new_scope(Some(scope));
        let class = Obj::new(
            Some(parent.clone().unwrap_or_else(|| self.protos.function.clone())),
            Kind::Function(Func::Class { def: def.clone(), scope: class_scope.clone(), parent, prototype: prototype.clone() }),
        );
        class.define("prototype", Value::Object(prototype.clone()), false);
        class.define("name", Value::str(def.name.as_deref().unwrap_or("")), false);
        class.define("length", Value::Number(def.constructor.as_ref().map_or(0, |c| c.params.len()) as f64), false);
        prototype.define("constructor", Value::Object(class.clone()), false);
        if let Some(name) = &def.name {
            declare(&class_scope, name, Value::Object(class.clone()), true);
        }
        for (is_static, key, kind, function) in &def.members {
            let target = if *is_static { class.clone() } else { prototype.clone() };
            let key = self.prop_key(key, &class_scope)?;
            let method = Value::Object(self.make_function(function, &class_scope, Some(target.clone())));
            match kind {
                MethodKind::Method => target.define(&key, method, false),
                MethodKind::Getter => self.define_accessor(&target, &key, Some(method), None, false),
                MethodKind::Setter => self.define_accessor(&target, &key, None, Some(method), false),
            }
        }
        // Make each property defined so far not show in for...in.
        for object in [&class, &prototype] {
            for (_, slot) in object.borrow_mut().props.iter_mut() {
                match slot {
                    Slot::Data { enumerable, .. } | Slot::Accessor { enumerable, .. } => *enumerable = false,
                }
            }
        }
        let static_scope = new_scope(Some(&class_scope));
        declare(&static_scope, &Rc::from("this"), Value::Object(class.clone()), false);
        declare(&static_scope, &Rc::from("%home"), Value::Object(class.clone()), false);
        for (is_static, key, value) in &def.fields {
            if *is_static {
                let key = self.prop_key(key, &static_scope)?;
                let value = match value {
                    Some(e) => self.eval(e, &static_scope)?,
                    None => Value::Undefined,
                };
                class.define(&key, value, true);
            }
        }
        Ok(Value::Object(class))
    }

    // Patterns.

    /// Puts `value` into `pattern`: declaring its names in `scope` (with
    /// `declare`: whether they're constant), or assigning to them.
    fn bind(&mut self, pattern: &Pattern, value: Value, scope: &Scope, declare_as: Option<bool>) -> Thrown<()> {
        match pattern {
            Pattern::Name(name) => match declare_as {
                Some(constant) => {
                    declare(scope, name, value, constant);
                    Ok(())
                }
                None => self.assign_var(scope, name, value),
            },
            Pattern::Member(Expr::Member(object, key, _)) => {
                let target = self.eval(object, scope)?;
                let key = self.prop_key(key, scope)?;
                self.put(&target, &key, value)
            }
            Pattern::Member(_) => self.throw("SyntaxError", "Invalid assignment target"),
            Pattern::Object(props, rest) => {
                if value.is_nullish() {
                    let what = self.display(&value);
                    return self.throw("TypeError", format!("Cannot destructure '{what}' as it is {what}."));
                }
                let mut used = Vec::new();
                for (key, inner, default) in props {
                    let key = self.prop_key(key, scope)?;
                    let mut item = self.get(&value, &key)?;
                    if matches!(item, Value::Undefined)
                        && let Some(default) = default
                    {
                        item = self.eval(default, scope)?;
                    }
                    used.push(key);
                    self.bind(inner, item, scope, declare_as)?;
                }
                if let Some(rest) = rest {
                    let remaining = self.object();
                    for key in self.keys(&value, false) {
                        if !used.contains(&key) {
                            let item = self.get(&value, &key)?;
                            remaining.define(&key, item, true);
                        }
                    }
                    self.bind(rest, Value::Object(remaining), scope, declare_as)?;
                }
                Ok(())
            }
            Pattern::Array(items, rest) => {
                let values = self.iterate(&value)?;
                for (i, item) in items.iter().enumerate() {
                    if let Some((inner, default)) = item {
                        let mut element = values.get(i).cloned().unwrap_or(Value::Undefined);
                        if matches!(element, Value::Undefined)
                            && let Some(default) = default
                        {
                            element = self.eval(default, scope)?;
                        }
                        self.bind(inner, element, scope, declare_as)?;
                    }
                }
                if let Some(rest) = rest {
                    let remaining = self.array(values.get(items.len()..).map(<[Value]>::to_vec).unwrap_or_default());
                    self.bind(rest, remaining, scope, declare_as)?;
                }
                Ok(())
            }
        }
    }

    // Statements.

    /// Statements in `scope`, with the functions they declare made first.
    fn exec_body(&mut self, body: &[Stmt], scope: &Scope) -> Thrown<Flow> {
        for stmt in body {
            if let Stmt::Function(def) = stmt {
                let function = self.make_function(def, scope, None);
                if let Some(name) = &def.name {
                    declare(scope, name, Value::Object(function), false);
                }
            }
        }
        for stmt in body {
            match self.exec(stmt, scope)? {
                Flow::Normal => {}
                other => return Ok(other),
            }
        }
        Ok(Flow::Normal)
    }

    fn block(&mut self, body: &[Stmt], scope: &Scope) -> Thrown<Flow> {
        if declares(body) {
            let inner = new_scope(Some(scope));
            self.exec_body(body, &inner)
        } else {
            self.exec_body(body, scope)
        }
    }

    fn exec(&mut self, stmt: &Stmt, scope: &Scope) -> Thrown<Flow> {
        self.tick()?;
        match stmt {
            Stmt::Expr(e) => {
                self.completion = self.eval(e, scope)?;
                Ok(Flow::Normal)
            }
            Stmt::Var(kind, declarations) => {
                for (pattern, init) in declarations {
                    let declare_as = match kind {
                        VarKind::Var => None,
                        VarKind::Let => Some(false),
                        VarKind::Const => Some(true),
                    };
                    match init {
                        Some(e) => {
                            let value = self.eval(e, scope)?;
                            self.name_function(&value, pattern);
                            self.bind(pattern, value, scope, declare_as)?;
                        }
                        None if declare_as.is_some() => self.bind(pattern, Value::Undefined, scope, declare_as)?,
                        None => {}
                    }
                }
                Ok(Flow::Normal)
            }
            Stmt::Function(_) | Stmt::Empty => Ok(Flow::Normal),
            Stmt::Class(def) => {
                let class = self.make_class(def, scope)?;
                if let Some(name) = &def.name {
                    declare(scope, name, class, false);
                }
                Ok(Flow::Normal)
            }
            Stmt::Return(e) => Ok(Flow::Return(match e {
                Some(e) => self.eval(e, scope)?,
                None => Value::Undefined,
            })),
            Stmt::If(test, yes, no) => {
                if truthy(&self.eval(test, scope)?) {
                    self.exec(yes, scope)
                } else if let Some(no) = no {
                    self.exec(no, scope)
                } else {
                    Ok(Flow::Normal)
                }
            }
            Stmt::Block(body) => self.block(body, scope),
            Stmt::While(..) | Stmt::DoWhile(..) | Stmt::For(..) | Stmt::ForIn { .. } => self.run_loop(stmt, scope, &[]),
            Stmt::Break(label) => Ok(Flow::Break(label.clone())),
            Stmt::Continue(label) => Ok(Flow::Continue(label.clone())),
            Stmt::Throw(e) => Err(self.eval(e, scope)?),
            Stmt::Try(block, handler, finalizer) => {
                let mut result = self.block(block, scope);
                if let (Err(thrown), Some((parameter, body))) = (&result, handler) {
                    let thrown = thrown.clone();
                    let inner = new_scope(Some(scope));
                    result = match parameter {
                        Some(p) => self.bind(p, thrown, &inner, Some(false)).and_then(|()| self.exec_body(body, &inner)),
                        None => self.exec_body(body, &inner),
                    };
                }
                if let Some(finalizer) = finalizer {
                    match self.block(finalizer, scope)? {
                        Flow::Normal => {}
                        other => return Ok(other),
                    }
                }
                result
            }
            Stmt::Switch(value, cases) => {
                let value = self.eval(value, scope)?;
                let inner = new_scope(Some(scope));
                let mut start = None;
                for (i, (test, _)) in cases.iter().enumerate() {
                    if let Some(test) = test {
                        let candidate = self.eval(test, &inner)?;
                        if strict_equals(&value, &candidate) {
                            start = Some(i);
                            break;
                        }
                    }
                }
                let start = start.or_else(|| cases.iter().position(|(test, _)| test.is_none()));
                if let Some(start) = start {
                    for (_, body) in &cases[start..] {
                        match self.exec_body(body, &inner)? {
                            Flow::Normal => {}
                            Flow::Break(None) => return Ok(Flow::Normal),
                            other => return Ok(other),
                        }
                    }
                }
                Ok(Flow::Normal)
            }
            Stmt::Labeled(label, body) => {
                let mut labels = vec![label.clone()];
                let mut inner = &**body;
                while let Stmt::Labeled(label, body) = inner {
                    labels.push(label.clone());
                    inner = &**body;
                }
                let flow = match inner {
                    Stmt::While(..) | Stmt::DoWhile(..) | Stmt::For(..) | Stmt::ForIn { .. } => self.run_loop(inner, scope, &labels)?,
                    other => self.exec(other, scope)?,
                };
                Ok(match flow {
                    Flow::Break(Some(label)) if labels.contains(&label) => Flow::Normal,
                    other => other,
                })
            }
        }
    }

    /// Gives an unnamed function the name it's assigned to.
    fn name_function(&self, value: &Value, pattern: &Pattern) {
        if let (Value::Object(o), Pattern::Name(name)) = (value, pattern) {
            let unnamed = matches!(&o.borrow().kind, Kind::Function(Func::Script { def, .. }) if def.name.is_none())
                || matches!(&o.borrow().kind, Kind::Function(Func::Class { def, .. }) if def.name.is_none());
            if unnamed {
                o.define("name", Value::String(name.clone()), false);
                if let Some((_, Slot::Data { enumerable, .. })) = o.borrow_mut().props.iter_mut().find(|(k, _)| &**k == "name") {
                    *enumerable = false;
                }
            }
        }
    }

    fn run_loop(&mut self, stmt: &Stmt, scope: &Scope, labels: &[Name]) -> Thrown<Flow> {
        match stmt {
            Stmt::While(test, body) => {
                while truthy(&self.eval(test, scope)?) {
                    let flow = self.exec(body, scope)?;
                    if let Some(done) = loop_flow(flow, labels) {
                        return Ok(done);
                    }
                    self.tick()?;
                }
                Ok(Flow::Normal)
            }
            Stmt::DoWhile(body, test) => {
                loop {
                    let flow = self.exec(body, scope)?;
                    if let Some(done) = loop_flow(flow, labels) {
                        return Ok(done);
                    }
                    if !truthy(&self.eval(test, scope)?) {
                        return Ok(Flow::Normal);
                    }
                }
            }
            Stmt::For(init, test, update, body) => {
                // `let` gets a fresh binding each time round, so closures
                // made in the body keep the value they saw.
                let per_iteration = matches!(init.as_deref(), Some(Stmt::Var(VarKind::Let | VarKind::Const, _)));
                let mut current = new_scope(Some(scope));
                if let Some(init) = init {
                    self.exec(init, &current)?;
                }
                // (Copied after the body, before the update: what the body's
                // closures saw stays as it was.)
                let fresh = |current: &Scope| {
                    let copy = new_scope(Some(scope));
                    copy.borrow_mut().vars = current.borrow().vars.clone();
                    copy
                };
                if per_iteration {
                    current = fresh(&current);
                }
                loop {
                    if let Some(test) = test
                        && !truthy(&self.eval(test, &current)?)
                    {
                        return Ok(Flow::Normal);
                    }
                    let flow = self.exec(body, &current)?;
                    if let Some(done) = loop_flow(flow, labels) {
                        return Ok(done);
                    }
                    if per_iteration {
                        current = fresh(&current);
                    }
                    if let Some(update) = update {
                        self.eval(update, &current)?;
                    }
                    self.tick()?;
                }
            }
            Stmt::ForIn { declare, target, object, body, of } => {
                let value = self.eval(object, scope)?;
                let declare_as = match declare {
                    Some(VarKind::Let) => Some(false),
                    Some(VarKind::Const) => Some(true),
                    _ => None,
                };
                let items: Vec<Value> = if *of {
                    self.iterate(&value)?
                } else {
                    if value.is_nullish() {
                        return Ok(Flow::Normal);
                    }
                    self.keys(&value, true).into_iter().map(Value::String).collect()
                };
                for item in items {
                    let inner = if declare_as.is_some() { new_scope(Some(scope)) } else { scope.clone() };
                    self.bind(target, item, &inner, declare_as)?;
                    let flow = self.exec(body, &inner)?;
                    if let Some(done) = loop_flow(flow, labels) {
                        return Ok(done);
                    }
                }
                Ok(Flow::Normal)
            }
            _ => self.exec(stmt, scope),
        }
    }

    // Expressions.

    fn prop_key(&mut self, key: &Key, scope: &Scope) -> Thrown<Rc<str>> {
        match key {
            Key::Static(name) => Ok(name.clone()),
            Key::Computed(e) => {
                let value = self.eval(e, scope)?;
                self.to_key(&value)
            }
        }
    }

    fn eval_items(&mut self, items: &[Item], scope: &Scope) -> Thrown<Vec<Value>> {
        let mut values = Vec::with_capacity(items.len());
        for item in items {
            match item {
                Item::Expr(e) => values.push(self.eval(e, scope)?),
                Item::Spread(e) => {
                    let value = self.eval(e, scope)?;
                    values.extend(self.iterate(&value)?);
                }
                Item::Hole => values.push(Value::Undefined),
            }
        }
        Ok(values)
    }

    pub fn eval(&mut self, expr: &Expr, scope: &Scope) -> Thrown<Value> {
        Ok(match expr {
            Expr::Number(n) => Value::Number(*n),
            Expr::Str(s) => Value::String(s.clone()),
            Expr::Template(pieces, expressions) => {
                let mut text = String::from(&*pieces[0]);
                for (piece, e) in pieces[1..].iter().zip(expressions) {
                    let value = self.eval(e, scope)?;
                    text.push_str(&self.to_string(&value)?);
                    text.push_str(piece);
                }
                Value::string(text)
            }
            Expr::Bool(b) => Value::Bool(*b),
            Expr::Null => Value::Null,
            Expr::Regex(regex) => Value::Object(self.make_regexp(regex.clone())),
            Expr::Ident(name) if &**name == "undefined" => Value::Undefined,
            Expr::Ident(name) => self.lookup(scope, name)?,
            Expr::This => self.lookup(scope, "this").unwrap_or(Value::Undefined),
            Expr::Super => return self.throw("SyntaxError", "'super' keyword unexpected here"),
            Expr::Array(items) => {
                let values = self.eval_items(items, scope)?;
                self.array(values)
            }
            Expr::Object(props) => self.eval_object(props, scope)?,
            Expr::Function(def) => {
                if let (Some(name), false) = (&def.name, def.arrow) {
                    // A named function expression can call itself by name.
                    let own = new_scope(Some(scope));
                    let function = self.make_function(def, &own, None);
                    declare(&own, name, Value::Object(function.clone()), false);
                    Value::Object(function)
                } else {
                    Value::Object(self.make_function(def, scope, None))
                }
            }
            Expr::Class(def) => self.make_class(def, scope)?,
            Expr::Unary(op, operand) => self.eval_unary(op, operand, scope)?,
            Expr::Update { op, prefix, target } => {
                let place = self.place(target, scope)?;
                let old = self.read(&place, scope)?;
                let old = self.to_number(&old)?;
                let new = if *op == "++" { old + 1.0 } else { old - 1.0 };
                self.write(&place, scope, Value::Number(new))?;
                Value::Number(if *prefix { new } else { old })
            }
            Expr::Binary(op, left, right) => {
                let a = self.eval(left, scope)?;
                let b = self.eval(right, scope)?;
                self.binary(op, a, b)?
            }
            Expr::Logical(op, left, right) => {
                let a = self.eval(left, scope)?;
                let short = match *op {
                    "&&" => !truthy(&a),
                    "||" => truthy(&a),
                    _ => !a.is_nullish(),
                };
                if short { a } else { self.eval(right, scope)? }
            }
            Expr::Assign(op, target, value) => self.eval_assign(op, target, value, scope)?,
            Expr::Conditional(test, yes, no) => {
                if truthy(&self.eval(test, scope)?) {
                    self.eval(yes, scope)?
                } else {
                    self.eval(no, scope)?
                }
            }
            Expr::Call(..) | Expr::Member(..) => self.eval_chain(expr, scope)?.unwrap_or(Value::Undefined),
            Expr::New(callee, args) => {
                let f = self.eval(callee, scope)?;
                let args = self.eval_items(args, scope)?;
                if !f.is_callable() {
                    return self.throw("TypeError", format!("{} is not a constructor", callee_name(callee)));
                }
                self.construct(&f, args)?
            }
            Expr::Await(operand) => {
                let value = self.eval(operand, scope)?;
                self.await_value(value)?
            }
            Expr::Sequence(all) => {
                let mut last = Value::Undefined;
                for e in all {
                    last = self.eval(e, scope)?;
                }
                last
            }
        })
    }

    fn eval_object(&mut self, props: &[Prop], scope: &Scope) -> Thrown<Value> {
        let object = self.object();
        for prop in props {
            match prop {
                Prop::Value(Key::Static(name), e) if &**name == "__proto__" => match self.eval(e, scope)? {
                    Value::Object(proto) => object.borrow_mut().proto = Some(proto),
                    Value::Null => object.borrow_mut().proto = None,
                    _ => {}
                },
                Prop::Value(key, e) => {
                    let key = self.prop_key(key, scope)?;
                    let value = self.eval(e, scope)?;
                    self.name_function(&value, &Pattern::Name(key.clone()));
                    object.define(&key, value, true);
                }
                Prop::Getter(key, f) => {
                    let key = self.prop_key(key, scope)?;
                    let getter = Value::Object(self.make_function(f, scope, Some(object.clone())));
                    self.define_accessor(&object, &key, Some(getter), None, true);
                }
                Prop::Setter(key, f) => {
                    let key = self.prop_key(key, scope)?;
                    let setter = Value::Object(self.make_function(f, scope, Some(object.clone())));
                    self.define_accessor(&object, &key, None, Some(setter), true);
                }
                Prop::Spread(e) => {
                    let source = self.eval(e, scope)?;
                    for key in self.keys(&source, false) {
                        let value = self.get(&source, &key)?;
                        object.define(&key, value, true);
                    }
                }
            }
        }
        Ok(Value::Object(object))
    }

    fn eval_unary(&mut self, op: &str, operand: &Expr, scope: &Scope) -> Thrown<Value> {
        Ok(match op {
            "typeof" => {
                let value = match operand {
                    // An undeclared name is "undefined", not an error.
                    Expr::Ident(name) => self.lookup(scope, name).unwrap_or(Value::Undefined),
                    other => self.eval(other, scope)?,
                };
                Value::str(type_of(&value))
            }
            "delete" => {
                if let Expr::Member(object, key, _) = operand {
                    let target = self.eval(object, scope)?;
                    let key = self.prop_key(key, scope)?;
                    if let Value::Object(o) = target {
                        let mut b = o.borrow_mut();
                        if b.frozen {
                            return Ok(Value::Bool(false));
                        }
                        if let (Kind::Array(items), Some(i)) = (&mut b.kind, index_of(&key)) {
                            if i < items.len() {
                                items[i] = Value::Undefined;
                            }
                        } else {
                            b.props.retain(|(k, _)| *k != key);
                        }
                    }
                    Value::Bool(true)
                } else {
                    Value::Bool(false)
                }
            }
            "void" => {
                self.eval(operand, scope)?;
                Value::Undefined
            }
            "!" => Value::Bool(!truthy(&self.eval(operand, scope)?)),
            "-" => {
                let value = self.eval(operand, scope)?;
                Value::Number(-self.to_number(&value)?)
            }
            "+" => {
                let value = self.eval(operand, scope)?;
                Value::Number(self.to_number(&value)?)
            }
            "~" => {
                let value = self.eval(operand, scope)?;
                Value::Number(!number::to_int32(self.to_number(&value)?) as f64)
            }
            other => return self.throw("SyntaxError", format!("unknown operator {other}")),
        })
    }

    fn eval_assign(&mut self, op: &str, target: &Pattern, value: &Expr, scope: &Scope) -> Thrown<Value> {
        if op == "=" {
            let value = self.eval(value, scope)?;
            self.name_function(&value, target);
            self.bind(target, value.clone(), scope, None)?;
            return Ok(value);
        }
        let place = self.place_of(target, scope)?;
        let current = self.read(&place, scope)?;
        let short = match op {
            "&&=" => Some(!truthy(&current)),
            "||=" => Some(truthy(&current)),
            "??=" => Some(!current.is_nullish()),
            _ => None,
        };
        let result = match short {
            Some(true) => return Ok(current),
            Some(false) => self.eval(value, scope)?,
            None => {
                let operand = self.eval(value, scope)?;
                self.binary(&op[..op.len() - 1], current, operand)?
            }
        };
        self.write(&place, scope, result.clone())?;
        Ok(result)
    }

    /// Where an assignment or `++` goes: a variable, or an object's
    /// property (worked out once).
    fn place(&mut self, target: &Expr, scope: &Scope) -> Thrown<(Option<Value>, Rc<str>)> {
        match target {
            Expr::Ident(name) => Ok((None, name.clone())),
            Expr::Member(object, key, _) => {
                let object = self.eval(object, scope)?;
                let key = self.prop_key(key, scope)?;
                Ok((Some(object), key))
            }
            _ => self.throw("SyntaxError", "Invalid assignment target"),
        }
    }

    fn place_of(&mut self, target: &Pattern, scope: &Scope) -> Thrown<(Option<Value>, Rc<str>)> {
        match target {
            Pattern::Name(name) => Ok((None, name.clone())),
            Pattern::Member(e) => self.place(e, scope),
            _ => self.throw("SyntaxError", "Invalid assignment target"),
        }
    }

    fn read(&mut self, place: &(Option<Value>, Rc<str>), scope: &Scope) -> Thrown<Value> {
        match place {
            (None, name) => self.lookup(scope, name),
            (Some(object), key) => self.get(object, key),
        }
    }

    fn write(&mut self, place: &(Option<Value>, Rc<str>), scope: &Scope, value: Value) -> Thrown<()> {
        match place {
            (None, name) => self.assign_var(scope, name, value),
            (Some(object), key) => self.put(object, key, value),
        }
    }

    fn chain_base(&mut self, expr: &Expr, scope: &Scope) -> Thrown<Option<Value>> {
        match expr {
            Expr::Member(..) | Expr::Call(..) => self.eval_chain(expr, scope),
            other => Ok(Some(self.eval(other, scope)?)),
        }
    }

    /// `super.key`: from the prototype of the object the method belongs to.
    fn super_member(&mut self, key: &Key, scope: &Scope) -> Thrown<Value> {
        let home = self.lookup(scope, "%home").map_err(|_| self.error("SyntaxError", "'super' keyword unexpected here"))?;
        let key = self.prop_key(key, scope)?;
        let this = self.lookup(scope, "this").unwrap_or(Value::Undefined);
        match home.as_object().and_then(Obj::proto) {
            Some(parent) => self.get_from(parent, &key, &this),
            None => Ok(Value::Undefined),
        }
    }

    /// A member or call, which `?.` may cut short (`None`).
    fn eval_chain(&mut self, expr: &Expr, scope: &Scope) -> Thrown<Option<Value>> {
        match expr {
            Expr::Member(object, key, optional) => {
                if let Expr::Super = **object {
                    return Ok(Some(self.super_member(key, scope)?));
                }
                let Some(base) = self.chain_base(object, scope)? else { return Ok(None) };
                if *optional && base.is_nullish() {
                    return Ok(None);
                }
                // An array's element, without making a key.
                if let Key::Computed(e) = &**key {
                    let index = self.eval(e, scope)?;
                    if let (Value::Number(n), Value::Object(o)) = (&index, &base)
                        && *n >= 0.0
                        && libm::trunc(*n) == *n
                        && let Kind::Array(items) = &o.borrow().kind
                    {
                        return Ok(Some(items.get(*n as usize).cloned().unwrap_or(Value::Undefined)));
                    }
                    let key = self.to_key(&index)?;
                    return Ok(Some(self.get(&base, &key)?));
                }
                let key = self.prop_key(key, scope)?;
                Ok(Some(self.get(&base, &key)?))
            }
            Expr::Call(callee, args, optional) => {
                let (function, this) = match &**callee {
                    Expr::Super => {
                        // super(...): the parent class's constructor, on this.
                        let class = self.lookup(scope, "%class").map_err(|_| self.error("SyntaxError", "'super' keyword unexpected here"))?;
                        let this = self.lookup(scope, "this")?;
                        let class = class.as_object().cloned().ok_or_else(|| self.error("SyntaxError", "'super' keyword unexpected here"))?;
                        let args = self.eval_items(args, scope)?;
                        if let Some(parent) = self.class_parent(&class) {
                            self.construct_into(&parent, this.clone(), args)?;
                        }
                        self.init_fields(&class, &this)?;
                        return Ok(Some(Value::Undefined));
                    }
                    Expr::Member(object, key, member_optional) if matches!(**object, Expr::Super) => {
                        let _ = member_optional;
                        let function = self.super_member(key, scope)?;
                        (function, self.lookup(scope, "this").unwrap_or(Value::Undefined))
                    }
                    Expr::Member(object, key, member_optional) => {
                        let Some(base) = self.chain_base(object, scope)? else { return Ok(None) };
                        if *member_optional && base.is_nullish() {
                            return Ok(None);
                        }
                        let key = self.prop_key(key, scope)?;
                        (self.get(&base, &key)?, base)
                    }
                    other => {
                        let Some(function) = self.chain_base(other, scope)? else { return Ok(None) };
                        (function, Value::Undefined)
                    }
                };
                if *optional && function.is_nullish() {
                    return Ok(None);
                }
                let args = self.eval_items(args, scope)?;
                if !function.is_callable() {
                    return self.throw("TypeError", format!("{} is not a function", callee_name(callee)));
                }
                Ok(Some(self.call(&function, this, args)?))
            }
            other => Ok(Some(self.eval(other, scope)?)),
        }
    }
}

impl Default for Interp {
    fn default() -> Interp {
        Interp::new()
    }
}
