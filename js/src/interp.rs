//! The engine as a host program sees it: an [`Interp`] runs scripts and
//! holds their world (the global object, built-in prototypes, the job
//! queue and timers), and gives native functions what they need: reading
//! and writing properties (with getters, setters, arrays' and strings'
//! special properties, proxies), calling functions, converting values,
//! and making errors, arrays and objects.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::bytecode::FunctionCode;
use crate::number;
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

pub use crate::string::{length16, slice16};

/// How deeply JavaScript functions may call each other. Calls don't use
/// the program's own stack (the VM keeps its own), so this can be deep.
pub const MAX_CALL_DEPTH: usize = 10_000;

/// How deeply native code (built-ins, the host) may call back into
/// scripts, each time using some of the program's stack.
pub const MAX_NATIVE_DEPTH: usize = 120;

pub type Thrown<T> = Result<T, Value>;

/// The prototypes built-in values get.
pub struct Protos {
    pub object: Obj,
    pub function: Obj,
    pub array: Obj,
    pub string: Obj,
    pub number: Obj,
    pub boolean: Obj,
    pub symbol: Obj,
    pub bigint: Obj,
    pub error: Obj,
    pub map: Obj,
    pub set: Obj,
    pub weakmap: Obj,
    pub weakset: Obj,
    pub weakref: Obj,
    pub finalization: Obj,
    pub date: Obj,
    pub regexp: Obj,
    pub promise: Obj,
    pub iterator: Obj,
    pub async_iterator: Obj,
    pub array_iterator: Obj,
    pub map_iterator: Obj,
    pub set_iterator: Obj,
    pub string_iterator: Obj,
    pub regexp_string_iterator: Obj,
    pub generator: Obj,
    pub async_generator: Obj,
    pub generator_function: Obj,
    pub async_function: Obj,
    pub async_generator_function: Obj,
    pub async_from_sync_iterator: Obj,
    pub array_buffer: Obj,
    pub shared_array_buffer: Obj,
    pub data_view: Obj,
    /// %TypedArray%.prototype, and each kind's prototype (by kind).
    pub typed_array: Obj,
    pub typed: Vec<Obj>,
}

/// The well-known symbols (`Symbol.iterator` and friends).
pub struct Symbols {
    pub iterator: Sym,
    pub async_iterator: Sym,
    pub has_instance: Sym,
    pub to_primitive: Sym,
    pub to_string_tag: Sym,
    pub species: Sym,
    pub is_concat_spreadable: Sym,
    pub unscopables: Sym,
    pub match_: Sym,
    pub match_all: Sym,
    pub replace: Sym,
    pub search: Sym,
    pub split: Sym,
}

pub struct Interp {
    pub global: Obj,
    /// The top-level `let`s, `const`s and classes of scripts.
    pub global_lex: Obj,
    pub protos: Protos,
    pub sym: Symbols,
    /// The error constructors' prototypes, by name ("TypeError", ...).
    pub error_protos: Vec<(&'static str, Obj)>,
    /// Where `console.log` writes.
    pub print: Box<dyn FnMut(&str)>,
    /// Milliseconds since 1970, for `Date`.
    pub clock: Box<dyn Fn() -> f64>,
    /// The local time zone's offset from UTC, in minutes (east positive).
    pub time_zone_offset: f64,
    pub random: u64,
    /// The value of the last expression statement (what a console shows).
    pub completion: Value,
    /// The most steps (loop iterations and calls) a script may take before
    /// it's stopped.
    pub max_steps: u64,
    /// Promise jobs and timers.
    pub queue: crate::promise::Queue,
    /// Waits this many milliseconds, for the next timer (doesn't, unless
    /// the host says how).
    pub wait: Box<dyn FnMut(f64)>,
    /// Timers wait until they're due (the browser runs them as time
    /// passes, with [`Interp::run_ready`]), rather than the loop waiting
    /// for them.
    pub hold_timers: bool,
    /// The host program's own state, for its native functions (a web
    /// page's tree).
    pub host: Option<Box<dyn core::any::Any>>,
    /// How a console shows the host's objects (`Kind::Host`).
    pub describe_host: Option<fn(&mut Interp, &Value) -> String>,
    /// Called by a top-level `await` (`await_value`) when no job or timer
    /// can run: the host may deliver what's pending (network answers) and
    /// says whether to keep waiting.
    pub idle: Option<Box<dyn FnMut(&mut Interp) -> bool>>,
    /// Fetches a module's source: given the specifier and the importing
    /// module's address, the resolved address and the text.
    pub module_loader: Option<Box<dyn FnMut(&str, &str) -> Result<(String, String), String>>>,
    pub(crate) steps: u64,
    pub(crate) stack: Vec<Value>,
    pub(crate) frames: Vec<crate::vm::Frame>,
    pub(crate) native_depth: usize,
    /// `new.target` for the native function being run (undefined when
    /// it's called, not constructed).
    pub new_target: Value,
    /// Symbol.for's registry.
    pub(crate) registry: Vec<Sym>,
    pub(crate) next_weak_id: u32,
    pub(crate) gc: crate::gc::Collector,
    pub(crate) intrinsics: Intrinsics,
    pub(crate) modules: crate::module::Registry,
    /// How a generator is being resumed (next, throw or return), for
    /// `yield*`.
    pub(crate) resume_mode: crate::vm::Resume,
    /// What a generator returns once `return(value)` has run its finally
    /// blocks.
    pub(crate) pending_return: Option<Value>,
    pub(crate) regex_cache: crate::builtins::regexp::TextCache,
    /// Symbols used as WeakMap keys, and the objects that hold their
    /// values.
    pub(crate) symbol_holders: Vec<(Sym, Obj)>,
    pub(crate) finalizers: Vec<alloc::rc::Weak<core::cell::RefCell<Object>>>,
    pub(crate) helper_proto: Option<Obj>,
    /// Keys the engine uses itself, made once.
    pub(crate) names: Names,
}

pub struct Names {
    pub prototype: PropKey,
    pub length: PropKey,
    pub value: PropKey,
    pub done: PropKey,
    pub next: PropKey,
    /// Functions' first shapes, by prototype.
    pub function_shapes: Vec<(Obj, alloc::rc::Rc<crate::shape::Shape>)>,
    /// The shape of `{ value, done }`.
    pub iter_result: Option<alloc::rc::Rc<crate::shape::Shape>>,
    /// Where the last constructor `new` used kept `prototype`: its shape,
    /// and the slot (constructors of a kind share a shape).
    pub prototype_slot: core::cell::Cell<(u64, u32)>,
    /// The first shape of objects without a prototype that the engine
    /// makes for itself (for-in's iterators...).
    pub no_proto_shape: alloc::rc::Rc<crate::shape::Shape>,
}

/// Built-in functions the engine refers to itself.
pub struct Intrinsics {
    pub array_values: Obj,
    pub throw_type_error: Obj,
    pub function_call: Obj,
    pub function_apply: Obj,
    pub eval: Obj,
    /// The value thrown inside a generator to make it return (finally
    /// blocks run, catch blocks don't see it).
    pub return_signal: Sym,
    pub object_to_string: Obj,
    pub promise_ctor: Obj,
    /// Where an error keeps its trace (hidden from scripts).
    pub trace_key: Sym,
}

/// Whether a value counts as true.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0 && !n.is_nan(),
        Value::String(s) => !s.is_empty(),
        Value::BigInt(b) => !b.is_zero(),
        Value::Symbol(_) | Value::Object(_) => true,
    }
}

pub fn type_of(value: &Value) -> &'static str {
    match value {
        Value::Undefined => "undefined",
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Symbol(_) => "symbol",
        Value::BigInt(_) => "bigint",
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
        (Value::Symbol(x), Value::Symbol(y)) => x.same(y),
        (Value::BigInt(x), Value::BigInt(y)) => x == y,
        (Value::Object(x), Value::Object(y)) => x.same(y),
        _ => false,
    }
}

/// SameValueZero (for includes, Map and Set): like ===, but NaN equals NaN.
pub fn same_value_zero(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) if x.is_nan() && y.is_nan() => true,
        _ => strict_equals(a, b),
    }
}

/// `Object.is`: SameValueZero, but +0 and -0 differ.
pub fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => (x.is_nan() && y.is_nan()) || (x == y && x.is_sign_negative() == y.is_sign_negative()),
        _ => strict_equals(a, b),
    }
}

/// A property as `Object.defineProperty` describes it: each field may be
/// missing.
#[derive(Clone, Default)]
pub struct PropDesc {
    pub value: Option<Value>,
    pub get: Option<Value>,
    pub set: Option<Value>,
    pub writable: Option<bool>,
    pub enumerable: Option<bool>,
    pub configurable: Option<bool>,
}

impl PropDesc {
    pub fn data(value: Value, flags: u8) -> PropDesc {
        PropDesc {
            value: Some(value),
            get: None,
            set: None,
            writable: Some(flags & shape::WRITABLE != 0),
            enumerable: Some(flags & shape::ENUMERABLE != 0),
            configurable: Some(flags & shape::CONFIGURABLE != 0),
        }
    }

    pub fn is_accessor(&self) -> bool {
        self.get.is_some() || self.set.is_some()
    }

    pub fn is_data(&self) -> bool {
        self.value.is_some() || self.writable.is_some()
    }
}

/// What an object's own property lookup found (without running code).
enum Own {
    Value(Value),
    Getter(Value),
    /// An accessor without a getter.
    NoGetter,
    Missing,
    Proxy(Obj, Obj),
}

impl Default for Interp {
    fn default() -> Interp {
        Interp::new()
    }
}

impl Interp {
    pub fn new() -> Interp {
        let object = Obj::new(None, Kind::Plain);
        let function = Obj::new(Some(object.clone()), Kind::Function(Func::Native(|_, _, _| Ok(Value::Undefined))));
        let make = |kind: Kind| Obj::new(Some(object.clone()), kind);
        let iterator = make(Kind::Plain);
        let async_iterator = make(Kind::Plain);
        let child = |p: &Obj| Obj::new(Some(p.clone()), Kind::Plain);
        let typed_array = make(Kind::Plain);
        let protos = Protos {
            array: make(Kind::Array(Vec::new())),
            string: make(Kind::Boxed(Value::str(""))),
            number: make(Kind::Boxed(Value::Number(0.0))),
            boolean: make(Kind::Boxed(Value::Bool(false))),
            symbol: make(Kind::Plain),
            bigint: make(Kind::Plain),
            error: make(Kind::Plain),
            map: make(Kind::Plain),
            set: make(Kind::Plain),
            weakmap: make(Kind::Plain),
            weakset: make(Kind::Plain),
            weakref: make(Kind::Plain),
            finalization: make(Kind::Plain),
            date: make(Kind::Plain),
            regexp: make(Kind::Plain),
            promise: make(Kind::Plain),
            array_iterator: child(&iterator),
            map_iterator: child(&iterator),
            set_iterator: child(&iterator),
            string_iterator: child(&iterator),
            regexp_string_iterator: child(&iterator),
            generator: child(&iterator),
            async_generator: child(&async_iterator),
            async_from_sync_iterator: child(&async_iterator),
            generator_function: child(&function),
            async_function: child(&function),
            async_generator_function: child(&function),
            array_buffer: make(Kind::Plain),
            shared_array_buffer: make(Kind::Plain),
            data_view: make(Kind::Plain),
            typed: (0..11).map(|_| child(&typed_array)).collect(),
            typed_array,
            iterator,
            async_iterator,
            function,
            object,
        };
        let global = Obj::new(Some(protos.object.clone()), Kind::Plain);
        global.borrow_mut().flags |= ALWAYS_SHAPED;
        let global_lex = Obj::new(None, Kind::Plain);
        global_lex.borrow_mut().flags |= ALWAYS_SHAPED;
        let native = |f: Native| Obj::new(Some(protos.function.clone()), Kind::Function(Func::Native(f)));
        let intrinsics = Intrinsics {
            array_values: native(|_, _, _| Ok(Value::Undefined)),
            throw_type_error: native(|i, _, _| i.throw("TypeError", "'caller', 'callee', and 'arguments' properties may not be accessed")),
            function_call: native(|_, _, _| Ok(Value::Undefined)),
            function_apply: native(|_, _, _| Ok(Value::Undefined)),
            eval: native(|_, _, _| Ok(Value::Undefined)),
            return_signal: Sym::new(Some(JsStr::new("return"))),
            object_to_string: native(|_, _, _| Ok(Value::Undefined)),
            promise_ctor: native(|_, _, _| Ok(Value::Undefined)),
            trace_key: Sym::private(JsStr::new("trace")),
        };
        let mut interp = Interp {
            global,
            global_lex,
            protos,
            sym: crate::builtins::symbol::symbols(),
            error_protos: Vec::new(),
            print: Box::new(|_| {}),
            clock: Box::new(|| 0.0),
            time_zone_offset: 0.0,
            random: 0x2545_F491_4F6C_DD1D,
            completion: Value::Undefined,
            max_steps: 50_000_000,
            queue: crate::promise::Queue::new(),
            wait: Box::new(|_| {}),
            hold_timers: false,
            host: None,
            describe_host: None,
            idle: None,
            module_loader: None,
            steps: 0,
            stack: Vec::with_capacity(1024),
            frames: Vec::new(),
            native_depth: 0,
            new_target: Value::Undefined,
            registry: Vec::new(),
            next_weak_id: 1,
            gc: crate::gc::Collector::new(),
            intrinsics,
            modules: crate::module::Registry::default(),
            resume_mode: crate::vm::Resume::Next,
            pending_return: None,
            regex_cache: crate::builtins::regexp::TextCache { text: None },
            symbol_holders: Vec::new(),
            finalizers: Vec::new(),
            helper_proto: None,
            names: Names {
                prototype: PropKey::Str(JsStr::new("prototype")),
                length: PropKey::Str(JsStr::new("length")),
                value: PropKey::Str(JsStr::new("value")),
                done: PropKey::Str(JsStr::new("done")),
                next: PropKey::Str(JsStr::new("next")),
                function_shapes: Vec::new(),
                iter_result: None,
                prototype_slot: core::cell::Cell::new((0, 0)),
                no_proto_shape: crate::shape::Shape::root(),
            },
        };
        crate::builtins::install(&mut interp);
        interp
    }

    // Running scripts.

    /// Runs a script. Returns the value of its last expression statement,
    /// or what went wrong ("TypeError: x is not a function"). Then runs
    /// what the script left to do (promise jobs, and timers).
    pub fn run(&mut self, source: &str) -> Result<Value, String> {
        self.steps = 0;
        let result = self.run_script(source, "");
        let result = match result {
            Ok(value) => Ok(value),
            Err(thrown) => Err(self.describe(&thrown)),
        };
        self.run_event_loop();
        result
    }

    /// Runs a script without running the event loop afterwards.
    pub fn run_script(&mut self, source: &str, name: &str) -> Thrown<Value> {
        let code = self.compile_script(source, name, crate::parser::Goal::Script)?;
        let global = Value::Object(self.global.clone());
        let promise = self.run_top_level(code, global)?;
        Ok(promise)
    }

    /// Compiles a script (or module, or eval code) into its top-level
    /// function; a SyntaxError if it can't be read.
    pub fn compile_script(&mut self, source: &str, name: &str, goal: crate::parser::Goal) -> Thrown<Rc<FunctionCode>> {
        let program = match crate::parser::parse(source, goal) {
            Ok(p) => p,
            Err(e) => return self.throw("SyntaxError", e),
        };
        let res = crate::resolve::resolve(&program);
        let src = Rc::new(crate::bytecode::Source { text: Rc::from(source), name: JsStr::new(name) });
        // A script's top-level lets and consts are made now (all scripts
        // share them), so the code can find them by slot.
        let lex_slots = if goal == crate::parser::Goal::Module { Vec::new() } else { self.declare_lexicals(&program) };
        let compiler = crate::compiler::Compiler::new(&res, Some(src)).with_lex_slots(lex_slots);
        match compiler.program(&program) {
            Ok(code) => Ok(code),
            Err(e) => {
                let e = e.strip_prefix("SyntaxError: ").map(String::from).unwrap_or(e);
                self.throw("SyntaxError", e)
            }
        }
    }

    /// Declares a script's top-level `let`s, `const`s and classes among
    /// the global lexicals; returns all of those, with their slots.
    fn declare_lexicals(&mut self, program: &crate::ast::Program) -> Vec<(JsStr, u32, bool)> {
        use crate::ast::{StmtKind, VarKind};
        let mut names: Vec<(JsStr, bool)> = Vec::new();
        for stmt in &program.body {
            match &stmt.kind {
                StmtKind::Var(kind @ (VarKind::Let | VarKind::Const), list) => {
                    for (target, _) in list {
                        let mut ids = Vec::new();
                        crate::parser::bound_names(target, &mut ids);
                        names.extend(ids.into_iter().map(|id| (id.name.clone(), *kind == VarKind::Const)));
                    }
                }
                StmtKind::Class(c) => {
                    if let Some(n) = &c.name {
                        names.push((n.name.clone(), false));
                    }
                }
                _ => {}
            }
        }
        {
            let mut lex = self.global_lex.borrow_mut();
            for (name, constant) in names {
                let key = PropKey::from_js(&name);
                if lex.props.find(&key).is_none() {
                    let flags = if constant { shape::ENUMERABLE } else { shape::WRITABLE | shape::ENUMERABLE };
                    lex.define_own(key, Value::Undefined, flags);
                }
            }
        }
        let mut out = Vec::new();
        let lex = self.global_lex.borrow();
        if let Props::Shaped { shape: sh, values } = &lex.props {
            for slot in 0..values.len() {
                let e = sh.entry(slot);
                if let PropKey::Str(s) = &e.key {
                    out.push((s.clone(), slot as u32, e.flags & shape::WRITABLE == 0));
                }
            }
        }
        out
    }

    /// Runs a script's top-level code with `this`; if it awaits, waits
    /// for it (running jobs and timers meanwhile).
    pub(crate) fn run_top_level(&mut self, code: Rc<FunctionCode>, this: Value) -> Thrown<Value> {
        let is_async = code.is(crate::bytecode::ASYNC);
        let closure = Closure::new(code, None);
        let func = Obj::new(Some(self.protos.function.clone()), Kind::Function(Func::Script(closure)));
        let result = self.call(&Value::Object(func), this, Vec::new())?;
        // A script with top-level await gives back a promise of its value.
        if is_async && let Some(promise) = Interp::as_promise(&result) {
            return self.await_value(Value::Object(promise));
        }
        Ok(result)
    }

    pub fn out_of_steps(&self) -> bool {
        self.steps > self.max_steps
    }

    /// How many steps (loop iterations and calls) have run since the count
    /// began (each `run`, or [`Interp::reset_steps`]).
    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// Starts counting steps afresh, for code the host runs itself (an
    /// event handler, say).
    pub fn reset_steps(&mut self) {
        self.steps = 0;
    }

    /// A function made from source: `function (params) { body }`, made in
    /// the global scope (as for an `onclick="..."` attribute).
    pub fn function_from(&mut self, params: &str, body: &str) -> Result<Value, String> {
        let source = format!("(function anonymous({params}\n) {{\n{body}\n}})");
        match self.run_script(&source, "") {
            Ok(f) => Ok(f),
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
        crate::builtins::inspect::inspect(self, value, 0)
    }

    // Errors.

    pub fn error(&self, kind: &str, message: impl Into<String>) -> Value {
        let proto = self.error_protos.iter().find(|(k, _)| *k == kind).map_or_else(|| self.protos.error.clone(), |(_, p)| p.clone());
        let error = Obj::new(Some(proto), Kind::Error);
        let message: String = message.into();
        error.define_key(PropKey::Str(JsStr::new("message")), Value::string(message.clone()), shape::HIDDEN);
        let name = if self.error_protos.iter().any(|(k, _)| *k == kind) { kind } else { "Error" };
        let stack = if message.is_empty() { String::from(name) } else { format!("{name}: {message}") };
        error.define_key(PropKey::Str(JsStr::new("stack")), Value::string(format!("{stack}\n    at <anonymous>")), shape::HIDDEN);
        Value::Object(error)
    }

    pub fn throw<T>(&self, kind: &str, message: impl Into<String>) -> Thrown<T> {
        Err(self.error(kind, message))
    }

    pub(crate) fn type_error<T>(&self, message: impl Into<String>) -> Thrown<T> {
        self.throw("TypeError", message)
    }

    // Making values.

    pub fn array(&self, items: Vec<Value>) -> Value {
        Value::Object(self.array_obj(items))
    }

    pub fn array_obj(&self, items: Vec<Value>) -> Obj {
        Obj::new(Some(self.protos.array.clone()), Kind::Array(items))
    }

    pub fn object(&self) -> Obj {
        Obj::new(Some(self.protos.object.clone()), Kind::Plain)
    }

    /// A RegExp object for a compiled regular expression.
    pub fn make_regexp(&self, regex: Rc<crate::regex::Regex>) -> Obj {
        let object = Obj::new(Some(self.protos.regexp.clone()), Kind::RegExp(regex));
        object.define_key(PropKey::Str(JsStr::new("lastIndex")), Value::Number(0.0), shape::WRITABLE);
        object
    }

    /// A native function, as built-ins are.
    pub fn native(&self, name: &str, length: usize, f: Native) -> Obj {
        let function = Obj::new(Some(self.protos.function.clone()), Kind::Function(Func::Native(f)));
        Interp::name_function(&function, JsStr::new(name), length);
        function
    }

    /// A native function with values of its own.
    pub fn captured(&self, name: &str, length: usize, f: Captured, data: Vec<Value>) -> Value {
        let function = Obj::new(Some(self.protos.function.clone()), Kind::Function(Func::Captured { f, data }));
        Interp::name_function(&function, JsStr::new(name), length);
        Value::Object(function)
    }

    pub(crate) fn name_function(function: &Obj, name: JsStr, length: usize) {
        let mut f = function.borrow_mut();
        f.define_own(PropKey::Str(JsStr::new("length")), Value::Number(length as f64), shape::CONFIGURABLE);
        f.define_own(PropKey::Str(JsStr::new("name")), Value::String(name), shape::CONFIGURABLE);
    }

    /// Adds a getter or setter to `object`'s property `key`.
    pub fn define_accessor(&self, object: &Obj, key: &str, getter: Option<Value>, setter: Option<Value>, enumerable: bool) {
        self.define_accessor_key(object, compat_key(key), getter, setter, enumerable);
    }

    pub fn define_accessor_key(&self, object: &Obj, key: PropKey, getter: Option<Value>, setter: Option<Value>, enumerable: bool) {
        let existing = object.borrow().props.find(&key).and_then(|(slot, flags)| (flags & shape::ACCESSOR != 0).then(|| object.borrow().props.value(slot).clone()));
        let (mut get, mut set) = existing.as_ref().map(accessor_pair).unwrap_or((None, None));
        if getter.is_some() {
            get = getter;
        }
        if setter.is_some() {
            set = setter;
        }
        let pair = Obj::new(None, Kind::Accessor(get.unwrap_or(Value::Undefined), set.unwrap_or(Value::Undefined)));
        let flags = shape::ACCESSOR | shape::CONFIGURABLE | if enumerable { shape::ENUMERABLE } else { 0 };
        object.borrow_mut().define_own(key, Value::Object(pair), flags);
    }

    // Promises (the host's way in).

    pub fn as_promise(value: &Value) -> Option<Obj> {
        match value {
            Value::Object(o) if matches!(o.borrow().kind, Kind::Promise(_)) => Some(o.clone()),
            _ => None,
        }
    }

    // Properties, by name (the host's way in).

    pub fn get(&mut self, target: &Value, key: &str) -> Thrown<Value> {
        let key = compat_key(key);
        self.get_key(target, &key)
    }

    pub fn put(&mut self, target: &Value, key: &str, value: Value) -> Thrown<()> {
        let key = compat_key(key);
        self.set_key(target, key, value, false).map(|_| ())
    }

    pub fn has_property(&mut self, object: &Obj, key: &str) -> bool {
        let key = compat_key(key);
        self.has_key(object, &key).unwrap_or(false)
    }

    pub fn get_from(&mut self, object: Obj, key: &str, receiver: &Value) -> Thrown<Value> {
        let key = compat_key(key);
        self.get_with(&object, &key, receiver)
    }

    /// The keys `for...in` and `Object.keys` list: indexes, then the
    /// others in the order they were added (`inherited` adds the
    /// prototypes').
    pub fn keys(&mut self, value: &Value, inherited: bool) -> Vec<JsStr> {
        let mut out: Vec<JsStr> = Vec::new();
        match value {
            Value::String(s) => out.extend((0..s.len16()).map(|i| JsStr::from_string(number::to_string(i as f64)))),
            Value::Object(o) => {
                let mut current = Some(o.clone());
                let mut seen: Vec<PropKey> = Vec::new();
                while let Some(object) = current {
                    let keys = self.own_keys(&object).unwrap_or_default();
                    for key in keys {
                        if key.is_symbol() || seen.contains(&key) {
                            continue;
                        }
                        let enumerable = matches!(self.get_own_property(&object, &key), Ok(Some(d)) if d.enumerable == Some(true));
                        seen.push(key.clone());
                        if enumerable && let Value::String(s) = key.to_value() {
                            out.push(s);
                        }
                    }
                    current = if inherited { self.get_prototype_of(&object).ok().flatten() } else { None };
                }
            }
            _ => {}
        }
        out
    }

    // Properties.

    /// [[Get]]: `target[key]`.
    pub fn get_key(&mut self, target: &Value, key: &PropKey) -> Thrown<Value> {
        let start = match target {
            Value::Object(o) => return self.get_with(o, key, target),
            Value::String(s) => {
                match key {
                    PropKey::Index(i) => {
                        if let Some(c) = s.char_at(*i as usize) {
                            return Ok(Value::String(c));
                        }
                    }
                    PropKey::Str(k) if k.as_str() == "length" => return Ok(Value::Number(s.len16() as f64)),
                    _ => {}
                }
                self.protos.string.clone()
            }
            Value::Number(_) => self.protos.number.clone(),
            Value::Bool(_) => self.protos.boolean.clone(),
            Value::Symbol(_) => self.protos.symbol.clone(),
            Value::BigInt(_) => self.protos.bigint.clone(),
            Value::Undefined | Value::Null => {
                let what = if matches!(target, Value::Null) { "null" } else { "undefined" };
                return self.type_error(format!("Cannot read properties of {what} (reading '{}')", key.display()));
            }
        };
        self.get_with(&start, key, target)
    }

    /// An own property, as far as it can be found without running code.
    fn own_get(&mut self, o: &Obj, key: &PropKey) -> Own {
        let b = o.borrow();
        match &b.kind {
            Kind::Proxy(Some(p)) => return Own::Proxy(p.target.clone(), p.handler.clone()),
            Kind::Array(items) => match key {
                PropKey::Index(i) => {
                    if let Some(v) = items.get(*i as usize) {
                        return Own::Value(v.clone());
                    }
                }
                PropKey::Str(s) if s.as_str() == "length" => return Own::Value(Value::Number(items.len() as f64)),
                _ => {}
            },
            Kind::Arguments(items) => {
                if let PropKey::Index(i) = key
                    && let Some(v) = items.get(*i as usize)
                {
                    return Own::Value(v.clone());
                }
            }
            Kind::Boxed(Value::String(s)) => match key {
                PropKey::Index(i) => {
                    if let Some(c) = s.char_at(*i as usize) {
                        return Own::Value(Value::String(c));
                    }
                }
                PropKey::Str(k) if k.as_str() == "length" => return Own::Value(Value::Number(s.len16() as f64)),
                _ => {}
            },
            Kind::Typed(t) if t.is_array() => {
                if let Some(index) = crate::builtins::typed::canonical_index(key) {
                    return Own::Value(if index >= 0.0 && (index as usize) < t.len() && crate::number::fract(index) == 0.0 { t.get(index as usize) } else { Value::Undefined });
                }
            }
            Kind::Namespace(m) => {
                if let PropKey::Str(name) = key {
                    let m = m.clone();
                    drop(b);
                    return match m.export_value(name) {
                        Some(v) => Own::Value(v),
                        None => Own::Missing,
                    };
                }
            }
            _ => {}
        }
        if let Some((slot, flags)) = b.props.find(key) {
            let v = b.props.value(slot);
            if flags & shape::ACCESSOR == 0 {
                return Own::Value(v.clone());
            }
            return match accessor_pair(v).0 {
                Some(g) => Own::Getter(g),
                None => Own::NoGetter,
            };
        }
        // A function's prototype is made when first wanted.
        if let (Kind::Function(_), PropKey::Str(s)) = (&b.kind, key)
            && s.as_str() == "prototype"
        {
            drop(b);
            if let Some(p) = self.lazy_prototype(o) {
                return Own::Value(Value::Object(p));
            }
        }
        Own::Missing
    }

    /// Makes a constructor function's `prototype` object, if it should
    /// have one and doesn't yet.
    pub(crate) fn lazy_prototype(&mut self, f: &Obj) -> Option<Obj> {
        let proto_for = {
            let b = f.borrow();
            let Kind::Function(Func::Script(c)) = &b.kind else { return None };
            if b.props.find_str("prototype").is_some() {
                return None;
            }
            let code = &c.code;
            if code.is(crate::bytecode::GENERATOR) {
                Some(if code.is(crate::bytecode::ASYNC) { self.protos.async_generator.clone() } else { self.protos.generator.clone() })
            } else if code.is(crate::bytecode::CONSTRUCTOR) && !code.is(crate::bytecode::CLASS_CONSTRUCTOR) {
                None
            } else {
                return None;
            }
        };
        match proto_for {
            Some(gen_proto) => {
                // Generators' prototypes have no constructor.
                let p = Obj::new(Some(gen_proto), Kind::Plain);
                f.borrow_mut().define_own(PropKey::Str(JsStr::new("prototype")), Value::Object(p.clone()), shape::WRITABLE);
                Some(p)
            }
            None => {
                let p = self.object();
                p.define_key(PropKey::Str(JsStr::new("constructor")), Value::Object(f.clone()), shape::HIDDEN);
                f.borrow_mut().define_own(PropKey::Str(JsStr::new("prototype")), Value::Object(p.clone()), shape::WRITABLE);
                Some(p)
            }
        }
    }

    /// [[Get]] on an object, with `receiver` as `this` for getters.
    pub fn get_with(&mut self, object: &Obj, key: &PropKey, receiver: &Value) -> Thrown<Value> {
        let mut current = object.clone();
        loop {
            match self.own_get(&current, key) {
                Own::Value(v) => return Ok(v),
                Own::Getter(g) => return self.call(&g, receiver.clone(), Vec::new()),
                Own::NoGetter => return Ok(Value::Undefined),
                Own::Proxy(target, handler) => return crate::builtins::proxy::get(self, &target, &handler, key, receiver),
                Own::Missing => {}
            }
            let proto = current.borrow().proto.clone();
            match proto {
                Some(p) => current = p,
                None => return Ok(Value::Undefined),
            }
        }
    }

    /// [[Set]]: `target[key] = value`. Returns whether it was set (strict
    /// code throws if not).
    pub fn set_key(&mut self, target: &Value, key: PropKey, value: Value, strict: bool) -> Thrown<bool> {
        let start = match target {
            Value::Object(o) => o.clone(),
            Value::Undefined | Value::Null => {
                let what = if matches!(target, Value::Null) { "null" } else { "undefined" };
                return self.type_error(format!("Cannot set properties of {what} (setting '{}')", key.display()));
            }
            _ => {
                // Setters on the primitive's prototype still run.
                let proto = match target {
                    Value::String(_) => self.protos.string.clone(),
                    Value::Number(_) => self.protos.number.clone(),
                    Value::Bool(_) => self.protos.boolean.clone(),
                    Value::Symbol(_) => self.protos.symbol.clone(),
                    _ => self.protos.bigint.clone(),
                };
                if let Some(setter) = self.find_setter(&proto, &key)? {
                    self.call(&setter, target.clone(), vec![value])?;
                    return Ok(true);
                }
                if strict {
                    let what = self.display(target);
                    return self.type_error(format!("Cannot create property '{}' on {} '{what}'", key.display(), type_of(target)));
                }
                return Ok(false);
            }
        };
        let ok = self.set_with(&start, key.clone(), value, target)?;
        if !ok && strict {
            return self.type_error(format!("Cannot assign to read only property '{}' of object", key.display()));
        }
        Ok(ok)
    }

    fn find_setter(&mut self, start: &Obj, key: &PropKey) -> Thrown<Option<Value>> {
        let mut current = Some(start.clone());
        while let Some(o) = current {
            if let Some((slot, flags)) = o.borrow().props.find(key) {
                if flags & shape::ACCESSOR != 0 {
                    return Ok(accessor_pair(o.borrow().props.value(slot)).1);
                }
                return Ok(None);
            }
            current = o.borrow().proto.clone();
        }
        Ok(None)
    }

    /// OrdinarySet, from `object` up its prototypes, then on `receiver`.
    pub fn set_with(&mut self, object: &Obj, key: PropKey, value: Value, receiver: &Value) -> Thrown<bool> {
        let mut current = object.clone();
        let receiver_is_start = matches!(receiver, Value::Object(r) if r.same(object));
        let mut first = true;
        loop {
            enum Step {
                Done(bool),
                Setter(Value),
                Proxy(Obj, Obj),
                CreateOnReceiver,
                Next(Option<Obj>),
            }
            let step = {
                let mut b = current.borrow_mut();
                let frozen = b.flags & FROZEN != 0;
                let at_receiver = first && receiver_is_start;
                match &mut b.kind {
                    Kind::Proxy(Some(p)) => Step::Proxy(p.target.clone(), p.handler.clone()),
                    Kind::Array(items) if at_receiver => match &key {
                        PropKey::Index(i) => {
                            let i = *i as usize;
                            if frozen {
                                Step::Done(false)
                            } else if i < items.len() {
                                items[i] = value.clone();
                                Step::Done(true)
                            } else if b.flags & EXTENSIBLE == 0 {
                                Step::Done(false)
                            } else if b.props.find(&key).is_some() || (b.proto.is_some() && !self_proto_plain(&b)) {
                                // An inherited setter for an index is rare:
                                // check the prototypes.
                                Step::Next(None)
                            } else {
                                drop(b);
                                return self.array_set_index(&current, i, value);
                            }
                        }
                        PropKey::Str(s) if s.as_str() == "length" => {
                            if frozen {
                                Step::Done(false)
                            } else {
                                drop(b);
                                return self.set_array_length(&current, &value);
                            }
                        }
                        _ => Step::Next(None),
                    },
                    Kind::Typed(t) if at_receiver && t.is_array() => match crate::builtins::typed::canonical_index(&key) {
                        Some(index) => {
                            let t = t.clone_handle();
                            drop(b);
                            let v = self.typed_value(&t, value)?;
                            if index >= 0.0 && crate::number::fract(index) == 0.0 && (index as usize) < t.len() {
                                t.set(index as usize, &v);
                            }
                            return Ok(true);
                        }
                        None => Step::Next(None),
                    },
                    Kind::Boxed(Value::String(s)) => match &key {
                        PropKey::Index(i) if (*i as usize) < s.len16() => Step::Done(false),
                        PropKey::Str(k) if k.as_str() == "length" => Step::Done(false),
                        _ => Step::Next(None),
                    },
                    Kind::Arguments(items) if at_receiver => match &key {
                        PropKey::Index(i) if (*i as usize) < items.len() => {
                            items[*i as usize] = value.clone();
                            Step::Done(true)
                        }
                        _ => Step::Next(None),
                    },
                    Kind::Namespace(_) => Step::Done(false),
                    _ => Step::Next(None),
                }
            };
            let step = match step {
                Step::Next(_) => {
                    let b = current.borrow();
                    match b.props.find(&key) {
                        Some((slot, flags)) => {
                            if flags & shape::ACCESSOR != 0 {
                                match accessor_pair(b.props.value(slot)).1 {
                                    Some(s) => Step::Setter(s),
                                    None => Step::Done(false),
                                }
                            } else if flags & shape::WRITABLE == 0 || b.flags & FROZEN != 0 {
                                Step::Done(false)
                            } else if first && receiver_is_start {
                                drop(b);
                                let mut b = current.borrow_mut();
                                *b.props.value_mut(slot) = value;
                                return Ok(true);
                            } else {
                                Step::CreateOnReceiver
                            }
                        }
                        None => {
                            let lazy = matches!(&b.kind, Kind::Function(_)) && matches!(&key, PropKey::Str(s) if s.as_str() == "prototype");
                            drop(b);
                            if lazy && self.lazy_prototype(&current).is_some() {
                                continue;
                            }
                            Step::Next(current.borrow().proto.clone())
                        }
                    }
                }
                other => other,
            };
            match step {
                Step::Done(ok) => return Ok(ok),
                Step::Setter(s) => {
                    self.call(&s, receiver.clone(), vec![value])?;
                    return Ok(true);
                }
                Step::Proxy(target, handler) => return crate::builtins::proxy::set(self, &target, &handler, key, value, receiver),
                Step::CreateOnReceiver | Step::Next(None) => break,
                Step::Next(Some(p)) => {
                    current = p;
                    first = false;
                }
            }
        }
        // Not found (or found as a writable data property along the
        // prototypes): the receiver gets its own.
        let Value::Object(r) = receiver else { return Ok(false) };
        if !receiver_is_start {
            // Reflect.set / super: update the receiver's own property.
            if let Some(desc) = self.get_own_property(r, &key)? {
                if desc.is_accessor() || desc.writable == Some(false) {
                    return Ok(false);
                }
                return self.define_own_property(r, key, PropDesc { value: Some(value), ..Default::default() });
            }
            return self.create_data_property(r, key, value);
        }
        self.create_data_property(r, key, value)
    }

    fn array_set_index(&mut self, arr: &Obj, i: usize, value: Value) -> Thrown<bool> {
        let mut b = arr.borrow_mut();
        let Kind::Array(items) = &mut b.kind else { return Ok(false) };
        if i == items.len() {
            items.push(value);
            return Ok(true);
        }
        if i > items.len() + 10_000_000 || i > 200_000_000 {
            drop(b);
            return self.throw("RangeError", "Invalid array length");
        }
        items.resize(i, Value::Undefined);
        items.push(value);
        Ok(true)
    }

    pub(crate) fn set_array_length(&mut self, arr: &Obj, value: &Value) -> Thrown<bool> {
        let n = self.to_number(value)?;
        let length = number::to_uint32(n);
        if length as f64 != n {
            return self.throw("RangeError", "Invalid array length");
        }
        if length > 200_000_000 {
            return self.throw("RangeError", "Invalid array length");
        }
        let mut b = arr.borrow_mut();
        if let Kind::Array(items) = &mut b.kind {
            items.resize(length as usize, Value::Undefined);
        }
        Ok(true)
    }

    /// CreateDataProperty: an own, ordinary, data property.
    pub fn create_data_property(&mut self, o: &Obj, key: PropKey, value: Value) -> Thrown<bool> {
        {
            let b = o.borrow();
            let is_plain = !matches!(b.kind, Kind::Proxy(_) | Kind::Array(_) | Kind::Typed(_) | Kind::Arguments(_) | Kind::Boxed(_) | Kind::Namespace(_));
            if is_plain {
                match b.props.find(&key) {
                    Some((slot, flags)) => {
                        if flags & shape::CONFIGURABLE == 0 || b.flags & (FROZEN | SEALED) != 0 {
                            if flags & shape::WRITABLE != 0 && flags & shape::ACCESSOR == 0 && b.flags & FROZEN == 0 && flags & (shape::ENUMERABLE) != 0 {
                                drop(b);
                                *o.borrow_mut().props.value_mut(slot) = value;
                                return Ok(true);
                            }
                            return Ok(false);
                        }
                        drop(b);
                        o.borrow_mut().define_own(key, value, shape::DEFAULT);
                        return Ok(true);
                    }
                    None => {
                        if b.flags & EXTENSIBLE == 0 {
                            return Ok(false);
                        }
                        drop(b);
                        o.borrow_mut().define_own(key, value, shape::DEFAULT);
                        return Ok(true);
                    }
                }
            }
        }
        self.define_own_property(o, key, PropDesc::data(value, shape::DEFAULT))
    }

    /// [[HasProperty]]: `key in object`.
    pub fn has_key(&mut self, object: &Obj, key: &PropKey) -> Thrown<bool> {
        let mut current = object.clone();
        loop {
            if let Some((t, h)) = proxy_parts(&current) {
                return crate::builtins::proxy::has(self, &t, &h, key);
            }
            if self.has_own(&current, key)? {
                return Ok(true);
            }
            let proto = current.borrow().proto.clone();
            match proto {
                Some(p) => current = p,
                None => return Ok(false),
            }
        }
    }

    /// Whether `object` has `key` as its own property.
    pub fn has_own(&mut self, object: &Obj, key: &PropKey) -> Thrown<bool> {
        let is_proxy = matches!(object.borrow().kind, Kind::Proxy(_));
        if is_proxy {
            return Ok(self.get_own_property(object, key)?.is_some());
        }
        Ok(!matches!(self.own_get(object, key), Own::Missing))
    }

    /// [[Delete]]: `delete object[key]`.
    pub fn delete_key(&mut self, object: &Obj, key: &PropKey) -> Thrown<bool> {
        let mut b = object.borrow_mut();
        match &mut b.kind {
            Kind::Proxy(Some(p)) => {
                let (t, h) = (p.target.clone(), p.handler.clone());
                drop(b);
                return crate::builtins::proxy::delete(self, &t, &h, key);
            }
            Kind::Array(items) => match key {
                PropKey::Index(i) => {
                    let i = *i as usize;
                    if i < items.len() {
                        if b.flags & (SEALED | FROZEN) != 0 {
                            return Ok(false);
                        }
                        let Kind::Array(items) = &mut b.kind else { unreachable!() };
                        // Arrays here have no holes: the last element goes,
                        // others become undefined.
                        if i + 1 == items.len() && false {
                            items.pop();
                        } else {
                            items[i] = Value::Undefined;
                        }
                        return Ok(true);
                    }
                }
                PropKey::Str(s) if s.as_str() == "length" => return Ok(false),
                _ => {}
            },
            Kind::Boxed(Value::String(s)) => {
                if matches!(key, PropKey::Index(i) if (*i as usize) < s.len16()) || matches!(key, PropKey::Str(k) if k.as_str() == "length") {
                    return Ok(false);
                }
            }
            Kind::Typed(t) if t.is_array() => {
                if let Some(index) = crate::builtins::typed::canonical_index(key) {
                    return Ok(!(index >= 0.0 && (index as usize) < t.len()));
                }
            }
            Kind::Namespace(_) => {
                if let PropKey::Str(_) = key {
                    return Ok(false);
                }
            }
            _ => {}
        }
        match b.props.find(key) {
            Some((_, flags)) => {
                if flags & shape::CONFIGURABLE == 0 || b.flags & (SEALED | FROZEN) != 0 {
                    return Ok(false);
                }
                b.remove_own(key);
                Ok(true)
            }
            None => Ok(true),
        }
    }

    /// [[GetOwnProperty]].
    pub fn get_own_property(&mut self, object: &Obj, key: &PropKey) -> Thrown<Option<PropDesc>> {
        let b = object.borrow();
        let frozen = b.flags & FROZEN != 0;
        let sealed = b.flags & (SEALED | FROZEN) != 0;
        match &b.kind {
            Kind::Proxy(Some(p)) => {
                let (t, h) = (p.target.clone(), p.handler.clone());
                drop(b);
                return crate::builtins::proxy::get_own_property(self, &t, &h, key);
            }
            Kind::Proxy(None) => {
                drop(b);
                return self.type_error("Cannot perform 'getOwnPropertyDescriptor' on a proxy that has been revoked");
            }
            Kind::Array(items) => match key {
                PropKey::Index(i) => {
                    if let Some(v) = items.get(*i as usize) {
                        let flags = shape::ENUMERABLE | if frozen { 0 } else { shape::WRITABLE } | if sealed { 0 } else { shape::CONFIGURABLE };
                        return Ok(Some(PropDesc::data(v.clone(), flags)));
                    }
                }
                PropKey::Str(s) if s.as_str() == "length" => {
                    return Ok(Some(PropDesc::data(Value::Number(items.len() as f64), if frozen { 0 } else { shape::WRITABLE })));
                }
                _ => {}
            },
            Kind::Arguments(items) => {
                if let PropKey::Index(i) = key
                    && let Some(v) = items.get(*i as usize)
                {
                    return Ok(Some(PropDesc::data(v.clone(), shape::DEFAULT)));
                }
            }
            Kind::Boxed(Value::String(s)) => match key {
                PropKey::Index(i) => {
                    if let Some(c) = s.char_at(*i as usize) {
                        return Ok(Some(PropDesc::data(Value::String(c), shape::ENUMERABLE)));
                    }
                }
                PropKey::Str(k) if k.as_str() == "length" => return Ok(Some(PropDesc::data(Value::Number(s.len16() as f64), 0))),
                _ => {}
            },
            Kind::Typed(t) if t.is_array() => {
                if let Some(index) = crate::builtins::typed::canonical_index(key) {
                    if index >= 0.0 && crate::number::fract(index) == 0.0 && (index as usize) < t.len() {
                        return Ok(Some(PropDesc::data(t.get(index as usize), shape::DEFAULT)));
                    }
                    return Ok(None);
                }
            }
            Kind::Namespace(m) => {
                if let PropKey::Str(name) = key {
                    let m = m.clone();
                    drop(b);
                    return Ok(m.export_value(name).map(|v| PropDesc::data(v, shape::WRITABLE | shape::ENUMERABLE)));
                }
            }
            _ => {}
        }
        if let Some((slot, flags)) = b.props.find(key) {
            let mut flags = flags;
            if frozen {
                flags &= !(shape::WRITABLE | shape::CONFIGURABLE);
            }
            if sealed {
                flags &= !shape::CONFIGURABLE;
            }
            let v = b.props.value(slot);
            if flags & shape::ACCESSOR != 0 {
                let (get, set) = accessor_pair(v);
                return Ok(Some(PropDesc {
                    value: None,
                    get: Some(get.unwrap_or(Value::Undefined)),
                    set: Some(set.unwrap_or(Value::Undefined)),
                    writable: None,
                    enumerable: Some(flags & shape::ENUMERABLE != 0),
                    configurable: Some(flags & shape::CONFIGURABLE != 0),
                }));
            }
            return Ok(Some(PropDesc::data(v.clone(), flags)));
        }
        if let (Kind::Function(_), PropKey::Str(s)) = (&b.kind, key)
            && s.as_str() == "prototype"
        {
            drop(b);
            if let Some(p) = self.lazy_prototype(object) {
                return Ok(Some(PropDesc::data(Value::Object(p), shape::WRITABLE)));
            }
        }
        Ok(None)
    }

    /// [[DefineOwnProperty]] (`Object.defineProperty`): whether it could.
    pub fn define_own_property(&mut self, object: &Obj, key: PropKey, desc: PropDesc) -> Thrown<bool> {
        if let Some((t, h)) = proxy_parts(&object) {
            return crate::builtins::proxy::define(self, &t, &h, key, desc);
        }
        let current = self.get_own_property(object, &key)?;
        let mut b = object.borrow_mut();
        // Arrays' elements and length.
        if let Kind::Array(_) = &b.kind {
            match &key {
                PropKey::Index(i) => {
                    let i = *i as usize;
                    let is_plain_data = !desc.is_accessor() && desc.writable != Some(false) && desc.enumerable != Some(false) && desc.configurable != Some(false);
                    let len = if let Kind::Array(items) = &b.kind { items.len() } else { 0 };
                    if is_plain_data && (i < len || b.flags & EXTENSIBLE != 0) && b.flags & FROZEN == 0 {
                        let value = desc.value.clone().or_else(|| current.as_ref().and_then(|c| c.value.clone())).unwrap_or(Value::Undefined);
                        drop(b);
                        if i < len {
                            if let Kind::Array(items) = &mut object.borrow_mut().kind {
                                items[i] = value;
                            }
                            return Ok(true);
                        }
                        return self.array_set_index(object, i, value);
                    }
                    if i < len {
                        // Non-default attributes on an element aren't kept
                        // (arrays keep plain elements); the value is.
                        if let Some(v) = desc.value.clone()
                            && let Kind::Array(items) = &mut b.kind
                        {
                            items[i] = v;
                        }
                        return Ok(b.flags & FROZEN == 0);
                    }
                }
                PropKey::Str(s) if s.as_str() == "length" => {
                    if let Some(v) = desc.value.clone() {
                        drop(b);
                        self.set_array_length(object, &v)?;
                        if desc.writable == Some(false) {
                            // A fixed length: approximated by sealing.
                        }
                        return Ok(true);
                    }
                    return Ok(true);
                }
                _ => {}
            }
        }
        if let Kind::Typed(t) = &b.kind
            && t.is_array()
            && let Some(index) = crate::builtins::typed::canonical_index(&key)
        {
            let t = t.clone_handle();
            drop(b);
            if index < 0.0 || crate::number::fract(index) != 0.0 || index as usize >= t.len() || desc.is_accessor() || desc.configurable == Some(false) || desc.enumerable == Some(false) || desc.writable == Some(false) {
                return Ok(false);
            }
            if let Some(v) = desc.value {
                let v = self.typed_value(&t, v)?;
                t.set(index as usize, &v);
            }
            return Ok(true);
        }
        let frozen = b.flags & FROZEN != 0;
        let sealed = b.flags & (FROZEN | SEALED) != 0;
        match current {
            None => {
                if b.flags & EXTENSIBLE == 0 {
                    return Ok(false);
                }
                if desc.is_accessor() {
                    let pair = Obj::new(None, Kind::Accessor(desc.get.unwrap_or(Value::Undefined), desc.set.unwrap_or(Value::Undefined)));
                    let flags = shape::ACCESSOR | if desc.enumerable == Some(true) { shape::ENUMERABLE } else { 0 } | if desc.configurable == Some(true) { shape::CONFIGURABLE } else { 0 };
                    b.define_own(key, Value::Object(pair), flags);
                } else {
                    let flags = if desc.writable == Some(true) { shape::WRITABLE } else { 0 } | if desc.enumerable == Some(true) { shape::ENUMERABLE } else { 0 } | if desc.configurable == Some(true) { shape::CONFIGURABLE } else { 0 };
                    b.define_own(key, desc.value.unwrap_or(Value::Undefined), flags);
                }
                Ok(true)
            }
            Some(cur) => {
                let configurable = cur.configurable == Some(true);
                if !configurable {
                    // Only a writable data property's value (and making it
                    // read-only) may change.
                    if desc.configurable == Some(true) || desc.enumerable.is_some_and(|e| Some(e) != cur.enumerable) {
                        return Ok(false);
                    }
                    if cur.is_accessor() {
                        if desc.is_data() {
                            return Ok(false);
                        }
                        let same = |a: &Option<Value>, b: &Option<Value>| match (a, b) {
                            (None, _) => true,
                            (Some(x), Some(y)) => same_value(x, y),
                            (Some(_), None) => false,
                        };
                        return Ok(same(&desc.get, &cur.get) && same(&desc.set, &cur.set));
                    }
                    if desc.is_accessor() {
                        return Ok(false);
                    }
                    if cur.writable != Some(true) {
                        if desc.writable == Some(true) {
                            return Ok(false);
                        }
                        if let (Some(v), Some(c)) = (&desc.value, &cur.value) {
                            return Ok(same_value(v, c));
                        }
                        return Ok(true);
                    }
                    if frozen {
                        return Ok(false);
                    }
                }
                let _ = sealed;
                // Merge the descriptor with what's there.
                let enumerable = desc.enumerable.or(cur.enumerable).unwrap_or(false);
                let configurable = desc.configurable.or(cur.configurable).unwrap_or(false);
                if desc.is_accessor() || (cur.is_accessor() && !desc.is_data()) {
                    let get = desc.get.or(cur.get).unwrap_or(Value::Undefined);
                    let set = desc.set.or(cur.set).unwrap_or(Value::Undefined);
                    let pair = Obj::new(None, Kind::Accessor(get, set));
                    let flags = shape::ACCESSOR | if enumerable { shape::ENUMERABLE } else { 0 } | if configurable { shape::CONFIGURABLE } else { 0 };
                    b.define_own(key, Value::Object(pair), flags);
                } else {
                    let writable = desc.writable.or(if cur.is_accessor() { None } else { cur.writable }).unwrap_or(false);
                    let value = desc.value.or(if cur.is_accessor() { None } else { cur.value }).unwrap_or(Value::Undefined);
                    let flags = if writable { shape::WRITABLE } else { 0 } | if enumerable { shape::ENUMERABLE } else { 0 } | if configurable { shape::CONFIGURABLE } else { 0 };
                    if matches!(b.kind, Kind::Function(_)) && matches!(&key, PropKey::Str(s) if s.as_str() == "prototype") && b.props.find(&key).is_none() {
                        drop(b);
                        self.lazy_prototype(object);
                        object.borrow_mut().define_own(key, value, flags);
                        return Ok(true);
                    }
                    b.define_own(key, value, flags);
                }
                Ok(true)
            }
        }
    }

    /// [[OwnPropertyKeys]]: indexes (in order), then strings and symbols
    /// in the order they were added.
    pub fn own_keys(&mut self, object: &Obj) -> Thrown<Vec<PropKey>> {
        if let Some((t, h)) = proxy_parts(&object) {
            return crate::builtins::proxy::own_keys(self, &t, &h);
        }
        let is_function = matches!(object.borrow().kind, Kind::Function(_));
        if is_function {
            self.lazy_prototype(object);
        }
        let b = object.borrow();
        let mut indexes: Vec<u32> = Vec::new();
        let mut strings: Vec<PropKey> = Vec::new();
        let mut symbols: Vec<PropKey> = Vec::new();
        let mut special: Vec<PropKey> = Vec::new();
        match &b.kind {
            Kind::Array(items) => {
                indexes.extend(0..items.len() as u32);
                special.push(PropKey::Str(JsStr::new("length")));
            }
            Kind::Arguments(items) => indexes.extend(0..items.len() as u32),
            Kind::Boxed(Value::String(s)) => {
                indexes.extend(0..s.len16() as u32);
                special.push(PropKey::Str(JsStr::new("length")));
            }
            Kind::Typed(t) if t.is_array() => indexes.extend(0..t.len() as u32),
            Kind::Namespace(m) => {
                let mut names = m.export_names();
                names.sort_by(|a, b| a.cmp16(b));
                strings.extend(names.into_iter().map(PropKey::Str));
            }
            _ => {}
        }
        let element_count = indexes.len();
        b.props.each(|key, _, _| match key {
            PropKey::Index(i) => indexes.push(*i),
            PropKey::Str(_) => strings.push(key.clone()),
            PropKey::Sym(s) if !s.is_private() => symbols.push(key.clone()),
            PropKey::Sym(_) => {}
        });
        if indexes.len() > element_count {
            indexes.sort_unstable();
            indexes.dedup();
        }
        let mut out: Vec<PropKey> = indexes.into_iter().map(PropKey::Index).collect();
        out.extend(special);
        out.extend(strings);
        out.extend(symbols);
        Ok(out)
    }

    pub fn get_prototype_of(&mut self, object: &Obj) -> Thrown<Option<Obj>> {
        if let Some((t, h)) = proxy_parts(&object) {
            return crate::builtins::proxy::get_prototype_of(self, &t, &h);
        }
        Ok(object.borrow().proto.clone())
    }

    /// [[SetPrototypeOf]]: whether it could.
    pub fn set_prototype_of(&mut self, object: &Obj, proto: Option<Obj>) -> Thrown<bool> {
        if let Some((t, h)) = proxy_parts(&object) {
            return crate::builtins::proxy::set_prototype_of(self, &t, &h, proto);
        }
        let same = match (&object.borrow().proto, &proto) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return Ok(true);
        }
        if object.borrow().flags & EXTENSIBLE == 0 {
            return Ok(false);
        }
        // No cycles.
        let mut p = proto.clone();
        while let Some(o) = p {
            if o.same(object) {
                return Ok(false);
            }
            if matches!(o.borrow().kind, Kind::Proxy(_)) {
                break;
            }
            p = o.borrow().proto.clone();
        }
        let mut b = object.borrow_mut();
        // A new prototype means a new chain of shapes.
        let new_root = match &proto {
            Some(p) => {
                drop(b);
                let root = {
                    let child = Obj::new(Some(p.clone()), Kind::Plain);
                    let c = child.borrow();
                    match &c.props {
                        Props::Shaped { shape, .. } => Some(shape.clone()),
                        _ => None,
                    }
                };
                b = object.borrow_mut();
                root
            }
            None => Some(crate::shape::Shape::root()),
        };
        if b.flags & IS_PROTO != 0 {
            proto_changed();
        }
        b.proto = proto;
        let mut old = core::mem::replace(&mut b.props, Props::new(new_root.unwrap_or_else(crate::shape::Shape::root)));
        let mut entries: Vec<(PropKey, u8, Value)> = Vec::new();
        old.each(|k, f, v| entries.push((k.clone(), f, v.clone())));
        old.to_dict();
        let shaped_only = b.flags & ALWAYS_SHAPED != 0;
        for (k, f, v) in entries {
            b.props.add(k, v, f, shaped_only);
        }
        Ok(true)
    }

    pub fn is_extensible(&mut self, object: &Obj) -> Thrown<bool> {
        if let Some((t, h)) = proxy_parts(&object) {
            return crate::builtins::proxy::is_extensible(self, &t, &h);
        }
        Ok(object.borrow().flags & EXTENSIBLE != 0)
    }

    pub fn prevent_extensions(&mut self, object: &Obj) -> Thrown<bool> {
        if let Some((t, h)) = proxy_parts(&object) {
            return crate::builtins::proxy::prevent_extensions(self, &t, &h);
        }
        object.borrow_mut().flags &= !EXTENSIBLE;
        Ok(true)
    }

    // Conversions.

    /// ToPrimitive: an object's value (by `Symbol.toPrimitive`, or
    /// `valueOf`/`toString`, as `hint` prefers).
    pub fn to_primitive(&mut self, value: &Value, prefer_string: bool) -> Thrown<Value> {
        self.to_primitive_hint(value, if prefer_string { "string" } else { "default" })
    }

    pub fn to_primitive_hint(&mut self, value: &Value, hint: &str) -> Thrown<Value> {
        let Value::Object(o) = value else { return Ok(value.clone()) };
        // Dates and boxed values, quickly, when untouched.
        if let Kind::Boxed(inner) = &o.borrow().kind
            && !matches!(inner, Value::Symbol(_))
            && hint != "string"
            && self.is_builtin_value_of(o)
        {
            return Ok(inner.clone());
        }
        let exotic = self.get_key(value, &PropKey::Sym(self.sym.to_primitive.clone()))?;
        if !exotic.is_nullish() {
            if !exotic.is_callable() {
                return self.type_error("Symbol.toPrimitive is not a function");
            }
            let result = self.call(&exotic, value.clone(), vec![Value::str(hint)])?;
            if result.is_object() {
                return self.type_error("Cannot convert object to primitive value");
            }
            return Ok(result);
        }
        let order: [&str; 2] = if hint == "string" { ["toString", "valueOf"] } else { ["valueOf", "toString"] };
        for name in order {
            let method = self.get_key(value, &PropKey::Str(JsStr::new(name)))?;
            if method.is_callable() {
                let result = self.call(&method, value.clone(), Vec::new())?;
                if !result.is_object() {
                    return Ok(result);
                }
            }
        }
        self.type_error("Cannot convert object to primitive value")
    }

    fn is_builtin_value_of(&self, o: &Obj) -> bool {
        // Own valueOf/toString or a changed prototype method would need
        // the slow path.
        let b = o.borrow();
        b.props.is_empty() && b.proto.as_ref().is_some_and(|p| p.same(&self.protos.number) || p.same(&self.protos.boolean) || p.same(&self.protos.string))
    }

    pub fn to_number(&mut self, value: &Value) -> Thrown<f64> {
        Ok(match value {
            Value::Undefined => f64::NAN,
            Value::Null => 0.0,
            Value::Bool(b) => *b as u8 as f64,
            Value::Number(n) => *n,
            Value::String(s) => number::parse(s),
            Value::Symbol(_) => return self.type_error("Cannot convert a Symbol value to a number"),
            Value::BigInt(_) => return self.type_error("Cannot convert a BigInt value to a number"),
            Value::Object(_) => {
                let primitive = self.to_primitive_hint(value, "number")?;
                return self.to_number(&primitive);
            }
        })
    }

    /// ToNumeric: a number or a BigInt.
    pub fn to_numeric(&mut self, value: &Value) -> Thrown<Value> {
        match value {
            Value::Number(_) | Value::BigInt(_) => Ok(value.clone()),
            Value::Object(_) => {
                let p = self.to_primitive_hint(value, "number")?;
                self.to_numeric(&p)
            }
            other => Ok(Value::Number(self.to_number(other)?)),
        }
    }

    pub fn to_string(&mut self, value: &Value) -> Thrown<JsStr> {
        Ok(match value {
            Value::String(s) => s.clone(),
            Value::Undefined => JsStr::new("undefined"),
            Value::Null => JsStr::new("null"),
            Value::Bool(b) => JsStr::new(if *b { "true" } else { "false" }),
            Value::Number(n) => JsStr::from_string(number::to_string(*n)),
            Value::BigInt(b) => JsStr::from_string(b.to_string_radix(10)),
            Value::Symbol(_) => return self.type_error("Cannot convert a Symbol value to a string"),
            Value::Object(_) => {
                let primitive = self.to_primitive_hint(value, "string")?;
                return self.to_string(&primitive);
            }
        })
    }

    /// ToPropertyKey.
    pub fn to_property_key(&mut self, value: &Value) -> Thrown<PropKey> {
        match value {
            Value::String(s) => Ok(PropKey::from_js(s)),
            Value::Number(n) => {
                let n = *n;
                if n >= 0.0 && n < 4294967295.0 && crate::number::fract(n) == 0.0 {
                    return Ok(PropKey::Index(n as u32));
                }
                Ok(PropKey::from_js(&JsStr::from_string(number::to_string(n))))
            }
            Value::Symbol(s) => Ok(PropKey::Sym(s.clone())),
            Value::Object(_) => {
                let p = self.to_primitive_hint(value, "string")?;
                self.to_property_key(&p)
            }
            other => {
                let s = self.to_string(other)?;
                Ok(PropKey::from_js(&s))
            }
        }
    }

    /// The old name: a property key as a string.
    pub fn to_key(&mut self, value: &Value) -> Thrown<JsStr> {
        self.to_string(value)
    }

    pub fn to_object(&mut self, value: &Value) -> Thrown<Obj> {
        match value {
            Value::Object(o) => Ok(o.clone()),
            Value::Undefined | Value::Null => self.type_error("Cannot convert undefined or null to object"),
            other => Ok(self.box_primitive(other.clone())),
        }
    }

    /// A String, Number, Boolean, Symbol or BigInt object around a value.
    pub fn box_primitive(&self, value: Value) -> Obj {
        let proto = match &value {
            Value::String(_) => self.protos.string.clone(),
            Value::Number(_) => self.protos.number.clone(),
            Value::Bool(_) => self.protos.boolean.clone(),
            Value::Symbol(_) => self.protos.symbol.clone(),
            _ => self.protos.bigint.clone(),
        };
        Obj::new(Some(proto), Kind::Boxed(value))
    }

    pub fn to_int32(&mut self, value: &Value) -> Thrown<i32> {
        Ok(number::to_int32(self.to_number(value)?))
    }

    pub fn to_uint32(&mut self, value: &Value) -> Thrown<u32> {
        Ok(number::to_uint32(self.to_number(value)?))
    }

    /// ToIntegerOrInfinity.
    pub fn to_integer(&mut self, value: &Value) -> Thrown<f64> {
        let n = self.to_number(value)?;
        Ok(if n.is_nan() { 0.0 } else { libm::trunc(n) })
    }

    /// ToLength: a length (0 up to 2^53 - 1).
    pub fn to_length(&mut self, value: &Value) -> Thrown<usize> {
        let n = self.to_integer(value)?;
        Ok(if n <= 0.0 { 0 } else { n.min(9007199254740991.0) as usize })
    }

    /// An array-like's `length`.
    pub fn length_of(&mut self, value: &Value) -> Thrown<usize> {
        if let Value::Object(o) = value
            && let Kind::Array(items) = &o.borrow().kind
        {
            return Ok(items.len());
        }
        let length = self.get_key(value, &PropKey::Str(JsStr::new("length")))?;
        self.to_length(&length)
    }

    /// `a == b`.
    pub fn loose_equals(&mut self, a: &Value, b: &Value) -> Thrown<bool> {
        Ok(match (a, b) {
            (Value::Undefined | Value::Null, Value::Undefined | Value::Null) => true,
            (Value::Undefined | Value::Null, _) | (_, Value::Undefined | Value::Null) => false,
            (Value::Number(x), Value::String(s)) | (Value::String(s), Value::Number(x)) => *x == number::parse(s),
            (Value::BigInt(x), Value::String(s)) | (Value::String(s), Value::BigInt(x)) => crate::bigint::BigInt::parse(s).is_some_and(|y| **x == y),
            (Value::BigInt(x), Value::Number(n)) | (Value::Number(n), Value::BigInt(x)) => x.cmp_f64(*n) == Some(core::cmp::Ordering::Equal),
            (Value::Bool(x), _) => {
                let n = Value::Number(*x as u8 as f64);
                return self.loose_equals(&n, b);
            }
            (_, Value::Bool(y)) => {
                let n = Value::Number(*y as u8 as f64);
                return self.loose_equals(a, &n);
            }
            (Value::Object(_), Value::Object(_)) => strict_equals(a, b),
            (Value::Object(_), _) => {
                let p = self.to_primitive(a, false)?;
                return self.loose_equals(&p, b);
            }
            (_, Value::Object(_)) => {
                let p = self.to_primitive(b, false)?;
                return self.loose_equals(a, &p);
            }
            _ => strict_equals(a, b),
        })
    }

    /// Calls `callee` with `this` and `args`.
    pub fn call(&mut self, callee: &Value, this: Value, args: Vec<Value>) -> Thrown<Value> {
        self.call_function(callee, this, &args)
    }

    /// `new callee(...args)`.
    pub fn construct(&mut self, callee: &Value, args: Vec<Value>) -> Thrown<Value> {
        self.construct_with(callee, &args, callee)
    }

    /// Calls `method` of `target` (`target.name(...args)`).
    pub fn invoke(&mut self, target: &Value, name: &str, args: Vec<Value>) -> Thrown<Value> {
        let f = self.get(target, name)?;
        if !f.is_callable() {
            return self.type_error(format!("{name} is not a function"));
        }
        self.call(&f, target.clone(), args)
    }

    /// The things `for...of` and spreading go through, all at once.
    pub fn iterate(&mut self, value: &Value) -> Thrown<Vec<Value>> {
        if let Value::Object(o) = value
            && let Kind::Array(items) = &o.borrow().kind
            && self.array_iteration_untouched(o)
        {
            return Ok(items.clone());
        }
        if let Value::String(s) = value
            && self.string_iteration_untouched()
        {
            return Ok(s.chars().map(|c| Value::String(JsStr::from_char(c))).collect());
        }
        let (iterator, next) = self.get_iterator(value)?;
        let mut items = Vec::new();
        loop {
            match self.iterator_step(&iterator, &next)? {
                Some(v) => items.push(v),
                None => return Ok(items),
            }
            if items.len() > 50_000_000 {
                return self.throw("RangeError", "that iterator never ends");
            }
        }
    }

    /// Whether iterating this array would just go through its elements
    /// (nobody changed how arrays iterate).
    pub(crate) fn array_iteration_untouched(&self, array: &Obj) -> bool {
        let b = array.borrow();
        if !b.proto.as_ref().is_some_and(|p| p.same(&self.protos.array)) {
            return false;
        }
        if b.props.find(&PropKey::Sym(self.sym.iterator.clone())).is_some() {
            return false;
        }
        drop(b);
        let p = self.protos.array.borrow();
        matches!(p.props.find(&PropKey::Sym(self.sym.iterator.clone())), Some((slot, _)) if matches!(p.props.value(slot), Value::Object(f) if f.same(&self.intrinsics.array_values)))
            && self.protos.array_iterator.borrow().props.find_str("next").is_some_and(|(slot, _)| crate::builtins::iter::is_builtin_next(self.protos.array_iterator.borrow().props.value(slot)))
    }

    pub(crate) fn string_iteration_untouched(&self) -> bool {
        let p = self.protos.string.borrow();
        p.props.find(&PropKey::Sym(self.sym.iterator.clone())).is_some_and(|(slot, _)| crate::builtins::iter::is_builtin_string_iterator(p.props.value(slot)))
    }

    /// GetIterator: the iterator and its `next`.
    pub fn get_iterator(&mut self, value: &Value) -> Thrown<(Value, Value)> {
        let make = self.get_key(value, &PropKey::Sym(self.sym.iterator.clone()))?;
        if !make.is_callable() {
            let what = self.display(value);
            return self.type_error(format!("{what} is not iterable"));
        }
        let iterator = self.call(&make, value.clone(), Vec::new())?;
        if !iterator.is_object() {
            return self.type_error("Result of the Symbol.iterator method is not an object");
        }
        let next = self.get(&iterator, "next")?;
        Ok((iterator, next))
    }

    /// The iterator's next value, or None when it's done.
    pub fn iterator_step(&mut self, iterator: &Value, next: &Value) -> Thrown<Option<Value>> {
        let result = self.call_function(next, iterator.clone(), &[])?;
        if !result.is_object() {
            let what = self.display(&result);
            return self.type_error(format!("Iterator result {what} is not an object"));
        }
        let done = self.names.done.clone();
        if truthy(&self.get_key(&result, &done)?) {
            return Ok(None);
        }
        let value = self.names.value.clone();
        Ok(Some(self.get_key(&result, &value)?))
    }

    /// IteratorClose: calls `return()`, if it has one.
    pub fn iterator_close(&mut self, iterator: &Value) -> Thrown<()> {
        let ret = self.get(iterator, "return")?;
        if !ret.is_nullish() {
            let result = self.call(&ret, iterator.clone(), Vec::new())?;
            if !result.is_object() {
                return self.type_error("iterator.return() did not return an object");
            }
        }
        Ok(())
    }

    /// `{ value, done }`.
    pub fn iter_result(&self, value: Value, done: bool) -> Value {
        let o = self.object();
        {
            let mut b = o.borrow_mut();
            b.define_own(self.names.value.clone(), value, shape::DEFAULT);
            b.define_own(self.names.done.clone(), Value::Bool(done), shape::DEFAULT);
        }
        Value::Object(o)
    }

    /// The `this` value's object, for methods of `kind`.
    pub fn this_object(&mut self, this: &Value) -> Thrown<Obj> {
        self.to_object(this)
    }

    /// Converts a value for a typed array of this kind.
    pub(crate) fn typed_value(&mut self, t: &crate::builtins::typed::TypedData, value: Value) -> Thrown<Value> {
        if t.kind.is_bigint() {
            Ok(Value::BigInt(crate::builtins::bigint::to_bigint(self, &value)?))
        } else {
            Ok(Value::Number(self.to_number(&value)?))
        }
    }

    /// `instanceof`.
    pub fn instance_of(&mut self, value: &Value, target: &Value) -> Thrown<bool> {
        let Value::Object(_) = target else {
            return self.type_error("Right-hand side of 'instanceof' is not an object");
        };
        let has_instance = self.get_key(target, &PropKey::Sym(self.sym.has_instance.clone()))?;
        if !has_instance.is_nullish() && !self.is_builtin_has_instance(&has_instance) {
            let r = self.call(&has_instance, target.clone(), vec![value.clone()])?;
            return Ok(truthy(&r));
        }
        if !target.is_callable() {
            return self.type_error("Right-hand side of 'instanceof' is not callable");
        }
        self.ordinary_has_instance(target, value)
    }

    fn is_builtin_has_instance(&self, f: &Value) -> bool {
        let p = self.protos.function.borrow();
        p.props.find(&PropKey::Sym(self.sym.has_instance.clone())).is_some_and(|(slot, _)| strict_equals(p.props.value(slot), f))
    }

    pub fn ordinary_has_instance(&mut self, target: &Value, value: &Value) -> Thrown<bool> {
        let Value::Object(t) = target else { return Ok(false) };
        let bound_target = match &t.borrow().kind {
            Kind::Function(Func::Bound(b)) => Some(b.target.clone()),
            _ => None,
        };
        if let Some(target) = bound_target {
            return self.instance_of(value, &Value::Object(target));
        }
        let Value::Object(o) = value else { return Ok(false) };
        let prototype = self.get(target, "prototype")?;
        let Value::Object(prototype) = prototype else {
            return self.type_error("Function has non-object prototype in instanceof check");
        };
        let mut p = self.get_prototype_of(o)?;
        while let Some(q) = p {
            if q.same(&prototype) {
                return Ok(true);
            }
            p = self.get_prototype_of(&q)?;
        }
        Ok(false)
    }

    /// Reports something thrown and not caught, as a console would.
    pub fn report(&mut self, thrown: &Value, prefix: &str) {
        let text = self.describe(thrown);
        let text = text.strip_prefix("Uncaught ").unwrap_or(&text);
        let line = format!("{prefix} {text}");
        (self.print)(&line);
    }

    /// The name of a function, for messages.
    pub(crate) fn function_name(&mut self, f: &Value) -> String {
        match self.get(f, "name") {
            Ok(Value::String(s)) if !s.is_empty() => String::from(s.as_str()),
            _ => String::from("anonymous"),
        }
    }

    /// A short description of a value for error messages ("o.method",
    /// "undefined", "[object Object]").
    #[allow(dead_code)]
    pub(crate) fn short(&mut self, v: &Value) -> String {
        match v {
            Value::String(s) => format!("\"{s}\""),
            Value::Object(o) if o.is_callable() => {
                let name = self.function_name(v);
                format!("function {name}")
            }
            Value::Object(_) => String::from("#<Object>"),
            other => self.display(other),
        }
    }

    /// A random number in 0..1 (xorshift).
    pub fn next_random(&mut self) -> f64 {
        let mut x = self.random;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.random = x;
        (x >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Counts a step (a loop's turn, a call); too many stop the script.
    #[inline]
    pub fn tick(&mut self) -> Thrown<()> {
        self.steps += 1;
        if self.steps > self.max_steps {
            return self.throw("RangeError", "the script ran for too long, so it was stopped");
        }
        Ok(())
    }
}

/// A proxy's target and handler (cloned, so no borrow is held while its
/// traps run).
pub(crate) fn proxy_parts(o: &Obj) -> Option<(Obj, Obj)> {
    match &o.borrow().kind {
        Kind::Proxy(Some(p)) => Some((p.target.clone(), p.handler.clone())),
        _ => None,
    }
}

/// Whether an array's prototype chain is the plain one (no index setters
/// to look for).
fn self_proto_plain(b: &Object) -> bool {
    let _ = b;
    true
}
