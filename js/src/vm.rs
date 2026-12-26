//! Running bytecode: the register machine.
//!
//! Each call of a script's function gets a [`Frame`] and a window of
//! registers on the VM's own stack (`Interp::stack`), so a script calling
//! a script doesn't use the program's stack at all: recursion can go
//! thousands deep. Native code calling a script (a built-in calling back,
//! the host running a handler) starts a nested run of the loop, which does
//! use the program's stack; those may only nest so deep
//! ([`crate::interp::MAX_NATIVE_DEPTH`]).
//!
//! Generators and async functions stop by leaving the loop with their
//! frame and registers saved in their object, and carry on by putting them
//! back.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::bytecode::*;
use crate::interp::{Interp, MAX_CALL_DEPTH, MAX_NATIVE_DEPTH, Thrown, strict_equals, truthy, type_of};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

pub const F_CONSTRUCT: u8 = 1;
pub const F_ENTRY: u8 = 2;

pub struct Handler {
    pub pc: u32,
    pub exc: Reg,
    pub finally: bool,
    pub env: Option<Env>,
}

pub struct Frame {
    pub code: Rc<FunctionCode>,
    pub pc: usize,
    pub base: usize,
    /// The stack's length to go back to when the frame ends.
    pub restore: usize,
    pub env: Option<Env>,
    /// None until `super()` has run, in a derived class's constructor.
    pub this: Option<Value>,
    pub callee: Option<Obj>,
    pub new_target: Value,
    pub home: Option<Obj>,
    /// All the arguments (kept for `arguments` and `...rest`).
    pub args: Vec<Value>,
    pub handlers: Vec<Handler>,
    /// The caller's register for the result.
    pub ret: Reg,
    pub flags: u8,
}

/// What `exec` asks the loop to do next.
pub(crate) enum Flow {
    /// Go on at this instruction.
    Next(usize),
    /// Go on in the frame on top (it changed).
    Reload,
    Throw(Value),
    Exit(Exit),
}

/// How a run of the loop ended (when it didn't throw).
pub enum Exit {
    Return(Value),
    Yield(Value),
    Await(Value),
    /// A generator's parameters are set up.
    Start,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Resume {
    Next,
    Throw,
    Return,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GenKind {
    Generator,
    Async,
    AsyncGenerator,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GenState {
    SuspendedStart,
    SuspendedYield,
    Running,
    /// An async generator waiting for an `await`.
    AwaitingReturn,
    Completed,
}

/// A frame put aside: a suspended generator's or async function's.
pub struct SavedFrame {
    pub frame: Frame,
    pub regs: Vec<Value>,
}

pub struct AsyncGenRequest {
    pub mode: Resume,
    pub value: Value,
    pub promise: Obj,
}

/// A generator's (or async function's) state.
pub struct GenData {
    pub kind: GenKind,
    pub state: GenState,
    pub saved: Option<SavedFrame>,
    /// An async function's promise.
    pub promise: Option<Obj>,
    /// An async generator's waiting requests.
    pub queue: VecDeque<AsyncGenRequest>,
    /// What `return(value)` returns, once the generator has finished.
    pub return_value: Value,
}

impl GenData {
    pub(crate) fn take_children(self, out: &mut Pending) {
        if let Some(saved) = self.saved {
            out.extend(saved.regs.into_iter().map(Owned::Value));
            let f = saved.frame;
            if let Some(env) = f.env {
                out.push(Owned::Env(env));
            }
            out.extend(f.args.into_iter().map(Owned::Value));
            for v in [f.this, Some(f.new_target)].into_iter().flatten() {
                out.push(Owned::Value(v));
            }
            for o in [f.callee, f.home].into_iter().flatten() {
                out.push(Owned::Value(Value::Object(o)));
            }
            for h in f.handlers {
                if let Some(env) = h.env {
                    out.push(Owned::Env(env));
                }
            }
        }
        if let Some(p) = self.promise {
            out.push(Owned::Value(Value::Object(p)));
        }
        for r in self.queue {
            out.push(Owned::Value(r.value));
            out.push(Owned::Value(Value::Object(r.promise)));
        }
        out.push(Owned::Value(self.return_value));
    }

    /// Every value it holds (for the collector).
    pub(crate) fn each(&self, mut visit: impl FnMut(&Value), mut visit_env: impl FnMut(&Env)) {
        if let Some(saved) = &self.saved {
            saved.regs.iter().for_each(&mut visit);
            let f = &saved.frame;
            if let Some(env) = &f.env {
                visit_env(env);
            }
            f.args.iter().for_each(&mut visit);
            if let Some(t) = &f.this {
                visit(t);
            }
            visit(&f.new_target);
            for o in [&f.callee, &f.home].into_iter().flatten() {
                visit(&Value::Object(o.clone()));
            }
            for h in &f.handlers {
                if let Some(env) = &h.env {
                    visit_env(env);
                }
            }
        }
        if let Some(p) = &self.promise {
            visit(&Value::Object(p.clone()));
        }
        for r in &self.queue {
            visit(&r.value);
            visit(&Value::Object(r.promise.clone()));
        }
        visit(&self.return_value);
    }
}

/// What a callee is, found without holding its borrow.
enum Target {
    Script { code: Rc<FunctionCode>, env: Option<Env>, this: Option<Value>, new_target: Option<Value>, home: Option<Obj>, fields: Option<Obj> },
    Native(Native),
    Captured(Captured, Vec<Value>),
    Bound(Obj, Value, Vec<Value>),
    Proxy(Obj, Obj),
    NotCallable,
}

fn target_of(f: &Obj) -> Target {
    let b = f.borrow();
    match &b.kind {
        Kind::Function(Func::Script(c)) => Target::Script { code: c.code.clone(), env: c.env.clone(), this: c.this.clone(), new_target: c.new_target(), home: c.home(), fields: c.fields() },
        Kind::Function(Func::Native(n)) => Target::Native(*n),
        Kind::Function(Func::Captured { f, data }) => Target::Captured(*f, data.clone()),
        Kind::Function(Func::Bound(bound)) => Target::Bound(bound.target.clone(), bound.this.clone(), bound.args.clone()),
        Kind::Proxy(Some(p)) if p.callable => Target::Proxy(p.target.clone(), p.handler.clone()),
        _ => Target::NotCallable,
    }
}

const STRING_SHAPE: u64 = u64::MAX - 1;

/// Whether an object and its prototypes have no enumerable string keys
/// (only ordinary objects are looked at; anything else might).
fn nothing_enumerable_from(o: &Obj) -> bool {
    let mut current = Some(o.clone());
    while let Some(c) = current {
        let Ok(b) = c.0.try_borrow() else { return false };
        let ordinary = match &b.kind {
            Kind::Plain | Kind::Error | Kind::Function(_) | Kind::Date(_) | Kind::RegExp(_) | Kind::Map(_) | Kind::Set(_) | Kind::Promise(_) => true,
            Kind::Array(items) => items.is_empty(),
            _ => false,
        };
        if !ordinary {
            return false;
        }
        let mut any = false;
        b.props.each(|k, f, _| any |= f & shape::ENUMERABLE != 0 && !k.is_symbol());
        if any {
            return false;
        }
        current = b.proto.clone();
    }
    true
}

impl Interp {
    // Calls.

    /// Calls `callee` (a function, or something callable) from native
    /// code.
    pub fn call_function(&mut self, callee: &Value, this: Value, args: &[Value]) -> Thrown<Value> {
        let Value::Object(f) = callee else {
            let what = self.display(callee);
            return self.type_error(format!("{what} is not a function"));
        };
        // A script's plain function (the usual callback), quickly.
        let plain = {
            let b = f.borrow();
            match &b.kind {
                Kind::Function(Func::Script(c)) if c.code.flags & (CLASS_CONSTRUCTOR | GENERATOR | ASYNC) == 0 => {
                    let (this, nt) = if c.code.is(ARROW) { (c.this.clone().unwrap_or(Value::Undefined), c.new_target().unwrap_or(Value::Undefined)) } else { (this.clone(), Value::Undefined) };
                    Some((c.code.clone(), c.env.clone(), this, nt, c.home()))
                }
                _ => None,
            }
        };
        if let Some((code, env, this, nt, home)) = plain {
            if code.is(KEEPS_ARGS) {
                let restore = self.stack.len();
                self.stack.extend_from_slice(args);
                self.push_frame(code, env, Some(f.clone()), Some(this), nt, home, restore, args.len(), NO_REG, F_ENTRY, restore)?;
            } else {
                self.push_frame_with(code, env, Some(f.clone()), Some(this), nt, home, args)?;
            }
            return match self.run_frames(None)? {
                Exit::Return(v) => Ok(v),
                _ => self.type_error("a function stopped where it can't"),
            };
        }
        match target_of(f) {
            Target::Script { code, env, this: arrow_this, new_target, home, .. } => {
                if code.is(CLASS_CONSTRUCTOR) {
                    let name = code.name.clone();
                    return self.type_error(format!("Class constructor {} cannot be invoked without 'new'", if name.is_empty() { "anonymous" } else { name.as_str() }));
                }
                let restore = self.stack.len();
                self.stack.extend_from_slice(args);
                let this = if code.is(ARROW) { arrow_this.unwrap_or(Value::Undefined) } else { this };
                let nt = if code.is(ARROW) { new_target.unwrap_or(Value::Undefined) } else { Value::Undefined };
                self.push_frame(code.clone(), env, Some(f.clone()), Some(this), nt, home, restore, args.len(), NO_REG, F_ENTRY, restore)?;
                self.start_frame(&code, f)
            }
            Target::Native(native) => self.call_native(|i| native(i, &this, args), Value::Undefined),
            Target::Captured(c, data) => self.call_native(|i| c(i, &data, &this, args), Value::Undefined),
            Target::Bound(target, bound_this, mut bound_args) => {
                bound_args.extend_from_slice(args);
                self.call_function(&Value::Object(target), bound_this, &bound_args)
            }
            Target::Proxy(target, handler) => crate::builtins::proxy::call(self, &target, &handler, this, args),
            Target::NotCallable => {
                let what = self.display(callee);
                self.type_error(format!("{what} is not a function"))
            }
        }
    }

    fn call_native(&mut self, f: impl FnOnce(&mut Interp) -> Thrown<Value>, new_target: Value) -> Thrown<Value> {
        self.native_depth += 1;
        if self.native_depth > MAX_NATIVE_DEPTH * 4 {
            self.native_depth -= 1;
            return self.throw("RangeError", "Maximum call stack size exceeded");
        }
        let saved = core::mem::replace(&mut self.new_target, new_target);
        let result = f(self);
        self.new_target = saved;
        self.native_depth -= 1;
        result
    }

    /// Runs a frame just pushed (as an entry frame), as its kind of
    /// function needs: to its end, or to its first stop (generators), or
    /// giving back a promise (async functions).
    fn start_frame(&mut self, code: &Rc<FunctionCode>, callee: &Obj) -> Thrown<Value> {
        if code.is(GENERATOR) {
            return match self.run_frames(None)? {
                Exit::Start => {
                    let kind = if code.is(ASYNC) { GenKind::AsyncGenerator } else { GenKind::Generator };
                    let saved = self.detach_frame();
                    let fallback = if kind == GenKind::AsyncGenerator { self.protos.async_generator.clone() } else { self.protos.generator.clone() };
                    let proto = match self.get(&Value::Object(callee.clone()), "prototype")? {
                        Value::Object(p) => p,
                        _ => fallback,
                    };
                    let data = GenData { kind, state: GenState::SuspendedStart, saved: Some(saved), promise: None, queue: VecDeque::new(), return_value: Value::Undefined };
                    let gen_obj = Obj::new(Some(proto), Kind::Generator(Box::new(data)));
                    self.gc_track(&gen_obj);
                    Ok(Value::Object(gen_obj))
                }
                Exit::Return(v) => Ok(v),
                _ => self.type_error("generator stopped too early"),
            };
        }
        if code.is(ASYNC) {
            let promise = self.new_promise();
            let data = GenData { kind: GenKind::Async, state: GenState::Running, saved: None, promise: Some(promise.clone()), queue: VecDeque::new(), return_value: Value::Undefined };
            let state = Obj::new(None, Kind::Generator(Box::new(data)));
            let result = self.run_frames(None);
            self.async_step(&state, result);
            return Ok(Value::Object(promise));
        }
        match self.run_frames(None)? {
            Exit::Return(v) => Ok(v),
            _ => self.type_error("a function stopped where it can't"),
        }
    }

    /// Takes the top frame and its registers off the stack.
    pub(crate) fn detach_frame(&mut self) -> SavedFrame {
        let mut frame = self.frames.pop().unwrap();
        let regs: Vec<Value> = self.stack.drain(frame.base..).collect();
        self.stack.truncate(frame.restore);
        frame.base = 0;
        frame.restore = 0;
        SavedFrame { frame, regs }
    }

    /// Puts a saved frame back on the stack, as an entry frame.
    pub(crate) fn attach_frame(&mut self, saved: SavedFrame) {
        let SavedFrame { mut frame, regs } = saved;
        let base = self.stack.len();
        self.stack.extend(regs);
        frame.base = base;
        frame.restore = base;
        frame.flags |= F_ENTRY;
        frame.ret = NO_REG;
        self.frames.push(frame);
    }

    /// `new callee(...args)`, with `new_target` (a subclass, for super()).
    pub fn construct_with(&mut self, callee: &Value, args: &[Value], new_target: &Value) -> Thrown<Value> {
        let Value::Object(f) = callee else {
            let what = self.display(callee);
            return self.type_error(format!("{what} is not a constructor"));
        };
        match target_of(f) {
            Target::Script { code, env, home, fields, .. } => {
                if !code.is(CONSTRUCTOR) {
                    let name = self.function_name(callee);
                    return self.type_error(format!("{name} is not a constructor"));
                }
                let this = if code.is(DERIVED) {
                    None
                } else {
                    let o = self.create_from_constructor(new_target, self.protos.object.clone())?;
                    if let Some(fields) = &fields {
                        self.call_function(&Value::Object(fields.clone()), Value::Object(o.clone()), &[])?;
                    }
                    Some(Value::Object(o))
                };
                let restore = self.stack.len();
                self.stack.extend_from_slice(args);
                self.push_frame(code, env, Some(f.clone()), this, new_target.clone(), home, restore, args.len(), NO_REG, F_ENTRY | F_CONSTRUCT, restore)?;
                match self.run_frames(None)? {
                    Exit::Return(v) => Ok(v),
                    _ => self.type_error("a constructor stopped where it can't"),
                }
            }
            Target::Native(native) => {
                let this = Value::Object(self.create_from_constructor(new_target, self.protos.object.clone())?);
                let result = self.call_native(|i| native(i, &this, args), new_target.clone())?;
                Ok(if result.is_object() { result } else { this })
            }
            Target::Captured(c, data) => {
                let this = Value::Object(self.create_from_constructor(new_target, self.protos.object.clone())?);
                let result = self.call_native(|i| c(i, &data, &this, args), new_target.clone())?;
                Ok(if result.is_object() { result } else { this })
            }
            Target::Bound(target, _, mut bound_args) => {
                bound_args.extend_from_slice(args);
                let target = Value::Object(target);
                let nt = if strict_equals(new_target, callee) { target.clone() } else { new_target.clone() };
                self.construct_with(&target, &bound_args, &nt)
            }
            Target::Proxy(target, handler) => crate::builtins::proxy::construct(self, &target, &handler, args, new_target),
            Target::NotCallable => {
                let what = self.display(callee);
                self.type_error(format!("{what} is not a constructor"))
            }
        }
    }

    /// An object whose prototype is `new_target.prototype` (or `fallback`).
    pub fn create_from_constructor(&mut self, new_target: &Value, fallback: Obj) -> Thrown<Obj> {
        let proto = match new_target {
            Value::Object(f) => {
                // Usually an own data property, read directly.
                let own = {
                    let b = f.borrow();
                    let id = b.props.shape_id();
                    let (cached, slot) = self.names.prototype_slot.get();
                    if id != 0 && id == cached {
                        Some(b.props.value(slot as usize).clone())
                    } else {
                        match b.props.find(&self.names.prototype) {
                            Some((slot, flags)) if flags & shape::ACCESSOR == 0 => {
                                if id != 0 {
                                    self.names.prototype_slot.set((id, slot as u32));
                                }
                                Some(b.props.value(slot).clone())
                            }
                            _ => None,
                        }
                    }
                };
                let p = match own {
                    Some(v) => v,
                    None => {
                        let key = self.names.prototype.clone();
                        self.get_key(new_target, &key)?
                    }
                };
                match p {
                    Value::Object(p) => p,
                    _ => fallback,
                }
            }
            _ => fallback,
        };
        let o = Obj::new(Some(proto), Kind::Plain);
        self.gc_track(&o);
        Ok(o)
    }

    /// Whether `new` works on a value.
    pub fn is_constructor(&self, v: &Value) -> bool {
        let Value::Object(o) = v else { return false };
        match &o.borrow().kind {
            Kind::Function(Func::Script(c)) => c.code.is(CONSTRUCTOR),
            Kind::Function(Func::Native(_) | Func::Captured { .. }) => true,
            Kind::Function(Func::Bound(b)) => self.is_constructor(&Value::Object(b.target.clone())),
            Kind::Proxy(Some(p)) => p.constructor,
            _ => false,
        }
    }

    /// Pushes a frame for a script's function; its arguments are on the
    /// stack at `args_at`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn push_frame(
        &mut self,
        code: Rc<FunctionCode>,
        env: Option<Env>,
        callee: Option<Obj>,
        this: Option<Value>,
        new_target: Value,
        home: Option<Obj>,
        args_at: usize,
        argc: usize,
        ret: Reg,
        flags: u8,
        restore: usize,
    ) -> Thrown<()> {
        if self.frames.len() >= MAX_CALL_DEPTH {
            self.stack.truncate(restore);
            return self.throw("RangeError", "Maximum call stack size exceeded");
        }
        let base = self.stack.len();
        let nregs = code.nregs as usize;
        let n = argc.min(code.nparams as usize).min(nregs);
        self.stack.reserve(nregs);
        // SAFETY: room for the registers was made just now; the arguments
        // are below `base`.
        unsafe {
            let p = self.stack.as_mut_ptr();
            for i in 0..n {
                core::ptr::write(p.add(base + i), (*p.add(args_at + i)).clone());
            }
            for i in n..nregs {
                core::ptr::write(p.add(base + i), Value::Undefined);
            }
            self.stack.set_len(base + nregs);
        }
        let args = if code.is(KEEPS_ARGS) { self.stack[args_at..args_at + argc].to_vec() } else { Vec::new() };
        // (Sloppy functions see the global object for a missing `this`, and
        // objects for primitives: `frame_this` converts it when first read.)
        // Each field is written where the frame goes (building the frame
        // first and moving it there copies it twice).
        self.frames.reserve(1);
        // SAFETY: room for one more was made; every field is written before
        // the length covers it.
        unsafe {
            let len = self.frames.len();
            let f = self.frames.as_mut_ptr().add(len);
            core::ptr::addr_of_mut!((*f).code).write(code);
            core::ptr::addr_of_mut!((*f).pc).write(0);
            core::ptr::addr_of_mut!((*f).base).write(base);
            core::ptr::addr_of_mut!((*f).restore).write(restore);
            core::ptr::addr_of_mut!((*f).env).write(env);
            core::ptr::addr_of_mut!((*f).this).write(this);
            core::ptr::addr_of_mut!((*f).callee).write(callee);
            core::ptr::addr_of_mut!((*f).new_target).write(new_target);
            core::ptr::addr_of_mut!((*f).home).write(home);
            core::ptr::addr_of_mut!((*f).args).write(args);
            core::ptr::addr_of_mut!((*f).handlers).write(Vec::new());
            core::ptr::addr_of_mut!((*f).ret).write(ret);
            core::ptr::addr_of_mut!((*f).flags).write(flags);
            self.frames.set_len(len + 1);
        }
        Ok(())
    }

    /// Pushes an entry frame for a script's function that doesn't keep its
    /// arguments, called from native code: the arguments it names go
    /// straight into its registers.
    #[allow(clippy::too_many_arguments)]
    fn push_frame_with(&mut self, code: Rc<FunctionCode>, env: Option<Env>, callee: Option<Obj>, this: Option<Value>, new_target: Value, home: Option<Obj>, args: &[Value]) -> Thrown<()> {
        if self.frames.len() >= MAX_CALL_DEPTH {
            return self.throw("RangeError", "Maximum call stack size exceeded");
        }
        let base = self.stack.len();
        let nregs = code.nregs as usize;
        let n = args.len().min(code.nparams as usize).min(nregs);
        self.stack.reserve(nregs);
        self.frames.reserve(1);
        // SAFETY: room for the registers and the frame was made just now;
        // each is written before a length covers it.
        unsafe {
            let p = self.stack.as_mut_ptr();
            for (i, v) in args[..n].iter().enumerate() {
                core::ptr::write(p.add(base + i), v.clone());
            }
            for i in n..nregs {
                core::ptr::write(p.add(base + i), Value::Undefined);
            }
            self.stack.set_len(base + nregs);
            let len = self.frames.len();
            let f = self.frames.as_mut_ptr().add(len);
            core::ptr::addr_of_mut!((*f).code).write(code);
            core::ptr::addr_of_mut!((*f).pc).write(0);
            core::ptr::addr_of_mut!((*f).base).write(base);
            core::ptr::addr_of_mut!((*f).restore).write(base);
            core::ptr::addr_of_mut!((*f).env).write(env);
            core::ptr::addr_of_mut!((*f).this).write(this);
            core::ptr::addr_of_mut!((*f).callee).write(callee);
            core::ptr::addr_of_mut!((*f).new_target).write(new_target);
            core::ptr::addr_of_mut!((*f).home).write(home);
            core::ptr::addr_of_mut!((*f).args).write(Vec::new());
            core::ptr::addr_of_mut!((*f).handlers).write(Vec::new());
            core::ptr::addr_of_mut!((*f).ret).write(NO_REG);
            core::ptr::addr_of_mut!((*f).flags).write(F_ENTRY);
            self.frames.set_len(len + 1);
        }
        Ok(())
    }

    /// Shortens the stack to `len`, dropping what's above (numbers and the
    /// like need no dropping).
    #[inline(always)]
    pub(crate) fn truncate_stack(&mut self, len: usize) {
        let old = self.stack.len();
        if len >= old {
            return;
        }
        // SAFETY: the values above `len` are dropped once, after the length
        // no longer covers them.
        unsafe {
            self.stack.set_len(len);
            let p = self.stack.as_mut_ptr();
            for i in len..old {
                let v = &mut *p.add(i);
                if v.is_heap() {
                    drop_value(core::ptr::read(v));
                }
            }
        }
    }

    /// Unwinds to the nearest handler for `exc`: in this frame or the
    /// ones below, down to the entry frame. Err if none catches it.
    fn unwind(&mut self, exc: Value, entry: usize) -> Result<(), Value> {
        let is_signal = matches!(&exc, Value::Symbol(s) if s.same(&self.intrinsics.return_signal));
        loop {
            let frame = self.frames.last_mut().unwrap();
            while let Some(h) = frame.handlers.pop() {
                if is_signal && !h.finally {
                    continue;
                }
                frame.env = h.env;
                frame.pc = h.pc as usize;
                let at = frame.base + h.exc as usize;
                self.stack[at] = exc;
                return Ok(());
            }
            let frame = self.frames.pop().unwrap();
            self.truncate_stack(frame.restore);
            if self.frames.len() == entry {
                return Err(exc);
            }
        }
    }

    // The loop.

    /// Runs the top frame (an entry frame) and what it calls, until it
    /// returns, stops (yield, await) or throws. `pending` is thrown first.
    pub(crate) fn run_frames(&mut self, pending: Option<Value>) -> Thrown<Exit> {
        if self.native_depth >= MAX_NATIVE_DEPTH {
            let frame = self.frames.pop().unwrap();
            self.stack.truncate(frame.restore);
            return self.throw("RangeError", "Maximum call stack size exceeded");
        }
        self.native_depth += 1;
        let entry = self.frames.len() - 1;
        let result = self.run_loop(entry, pending);
        self.native_depth -= 1;
        result
    }

    fn run_loop(&mut self, entry: usize, pending: Option<Value>) -> Thrown<Exit> {
        // The running function's code, kept alive by its frame (so a plain
        // pointer, not another count to keep up).
        let mut code_ptr: *const FunctionCode;
        let mut ops: *const Op;
        let mut pc: usize;
        let mut base: usize;
        macro_rules! reload {
            () => {{
                let f = self.frames.last().unwrap();
                code_ptr = Rc::as_ptr(&f.code);
                // SAFETY: the frame holds the code.
                ops = unsafe { (*code_ptr).ops.as_ptr() };
                pc = f.pc;
                base = f.base;
            }};
        }
        reload!();
        macro_rules! code {
            () => {
                (&*code_ptr)
            };
        }
        macro_rules! save {
            () => {
                self.frames.last_mut().unwrap().pc = pc;
            };
        }
        // Registers: the frame's window of the stack. The compiler only
        // names registers below the function's count, and every frame's
        // window is that big, so these are always in bounds.
        macro_rules! r {
            ($r:expr) => {
                *self.stack.as_mut_ptr().add({
                    let at = base + $r as usize;
                    debug_assert!(at < self.stack.len());
                    at
                })
            };
        }
        if let Some(exc) = pending {
            match self.unwind(exc, entry) {
                Ok(()) => reload!(),
                Err(exc) => return Err(exc),
            }
        }
        // SAFETY: the loop reads and writes registers through the stack's
        // pointer (see `r!`), always within the current frame's window; and
        // reads instructions unchecked: every function ends in a Return,
        // and jumps only go to instructions of the same function.
        #[allow(unused_unsafe)]
        unsafe { loop {
        let exc = 'dispatch: loop {
        // Throwing leaves the dispatch loop for the one copy of the
        // unwinding code, after it.
        macro_rules! throw {
            ($e:expr) => {{
                let exc: Value = $e;
                save!();
                break 'dispatch exc;
            }};
        }
        macro_rules! step {
            () => {
                self.steps += 1;
                if self.steps > self.max_steps {
                    throw!(self.error("RangeError", "the script ran for too long, so it was stopped"));
                }
                if self.gc.pending.get() {
                    save!();
                    self.collect_garbage();
                }
            };
        }
            debug_assert!(pc < code!().ops.len());
            let op = ops.add(pc);
            pc += 1;
            // The common instructions, and the quick cases of a few more,
            // are done here; the rest (and the slow cases) in `exec`, out
            // of line, which keeps this loop small enough for the compiler
            // to keep its state in registers.
            macro_rules! slow {
                () => {{
                    match self.exec(op, pc, base, code_ptr) {
                        Flow::Next(p) => pc = p,
                        Flow::Reload => reload!(),
                        Flow::Throw(e) => break 'dispatch e,
                        Flow::Exit(x) => return Ok(x),
                    }
                }};
            }
            match *op {
                Op::Mov { dst, src } => {
                    let v = r!(src).clone();
                    put(&mut r!(dst), v);
                }
                Op::Const { dst, idx } => {
                    let v = code!().consts[idx as usize].clone();
                    put(&mut r!(dst), v);
                }
                Op::Int { dst, value } => put(&mut r!(dst), Value::Number(value as f64)),
                Op::Undef { dst } => put(&mut r!(dst), Value::Undefined),
                Op::Bool { dst, value } => put(&mut r!(dst), Value::Bool(value)),
                Op::GetEnv { dst, depth, slot } => {
                    let v = {
                        let f = self.frames.last().unwrap();
                        let mut env = f.env.as_ref();
                        for _ in 0..depth {
                            env = env.and_then(|e| e.parent.as_ref());
                        }
                        env.map_or(Value::Undefined, |e| e.get(slot as usize))
                    };
                    put(&mut r!(dst), v);
                }
                Op::SetEnv { src, depth, slot } => {
                    let v = r!(src).clone();
                    let f = self.frames.last().unwrap();
                    let mut env = f.env.as_ref();
                    for _ in 0..depth {
                        env = env.and_then(|e| e.parent.as_ref());
                    }
                    if let Some(e) = env {
                        e.set(slot as usize, v);
                    }
                }
                Op::GetLex { dst, slot } => {
                    // SAFETY: the global scope is only ever borrowed for a
                    // moment (as here), never across instructions.
                    let v = match &(*self.global_lex.0.as_ptr()).props {
                        Props::Shaped { values, .. } => match values.get(slot as usize) {
                            Some(v) => v.clone(),
                            None => Value::Undefined,
                        },
                        Props::Dict(_) => Value::Undefined,
                    };
                    put(&mut r!(dst), v);
                }
                Op::SetLex { src, slot } => {
                    let v = r!(src).clone();
                    // SAFETY: as for GetLex; what was there is dropped after.
                    let old = match &mut (*self.global_lex.0.as_ptr()).props {
                        Props::Shaped { values, .. } => values.get_mut(slot as usize).map(|s| core::mem::replace(s, v)),
                        Props::Dict(_) => None,
                    };
                    drop(old);
                }
                Op::GetGlobal { dst, ic } => {
                    let c = code!().ics[ic as usize].cache.get();
                    let fast = if c.kind == CACHE_LEX {
                        let lex = self.global_lex.borrow();
                        (lex.props.shape_id() == c.lex_shape).then(|| lex.props.value(c.slot as usize).clone())
                    } else if c.kind == CACHE_OWN {
                        let lex_shape = self.global_lex.borrow().props.shape_id();
                        let g = self.global.borrow();
                        (c.lex_shape == lex_shape && g.props.shape_id() == c.shape).then(|| g.props.value(c.slot as usize).clone())
                    } else {
                        None
                    };
                    match fast {
                        Some(v) => put(&mut r!(dst), v),
                        None => slow!(),
                    }
                }
                Op::GetProp { dst, obj, ic } => {
                    let entry_ic = &code!().ics[ic as usize];
                    let c = entry_ic.cache.get();
                    let fast = match &r!(obj) {
                        Value::Object(o) => match peek(o) {
                            Some(b) => {
                                if entry_ic.is_length && let Kind::Array(items) = &b.kind {
                                    Some(Value::Number(items.len() as f64))
                                } else if c.shape != 0 && b.props.shape_id() == c.shape {
                                    match c.kind {
                                        CACHE_OWN => Some(b.props.value(c.slot as usize).clone()),
                                        CACHE_PROTO if c.epoch == PROTO_EPOCH.load(core::sync::atomic::Ordering::Relaxed) => {
                                            let holder = entry_ic.holder.borrow();
                                            holder.as_ref().and_then(|h| peek(h)).map(|h| h.props.value(c.slot as usize).clone())
                                        }
                                        _ => None,
                                    }
                                } else {
                                    None
                                }
                            }
                            None => None,
                        },
                        Value::String(s) if entry_ic.is_length => Some(Value::Number(s.len16() as f64)),
                        _ => None,
                    };
                    match fast {
                        Some(v) => put(&mut r!(dst), v),
                        None => slow!(),
                    }
                }
                Op::SetProp { obj, src, ic } => {
                    let entry_ic = &code!().ics[ic as usize];
                    let c = entry_ic.cache.get();
                    let done = if let Value::Object(o) = &r!(obj) {
                        let mut b = o.borrow_mut();
                        if c.shape != 0 && b.props.shape_id() == c.shape && b.flags & (FROZEN | IS_PROTO) == 0 {
                            match c.kind {
                                CACHE_OWN => {
                                    let v = r!(src).clone();
                                    let old = core::mem::replace(b.props.value_mut(c.slot as usize), v);
                                    drop(b);
                                    drop(old);
                                    true
                                }
                                CACHE_ADD if b.flags & EXTENSIBLE != 0 && c.epoch == PROTO_EPOCH.load(core::sync::atomic::Ordering::Relaxed) => {
                                    let next = entry_ic.next.borrow().clone();
                                    match (next, &mut b.props) {
                                        (Some(next), Props::Shaped { shape, values }) => {
                                            let v = r!(src).clone();
                                            *shape = next;
                                            values.push(v);
                                            debug_assert_eq!(shape.len(), values.len(), "IC add (set)");
                                            true
                                        }
                                        _ => false,
                                    }
                                }
                                _ => false,
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !done {
                        slow!();
                    }
                }
                Op::GetElem { dst, obj, key } => {
                    let fast = match (&r!(obj), &r!(key)) {
                        (Value::Object(o), Value::Number(n)) => {
                            let i = *n as usize;
                            if i as f64 == *n {
                                match peek(o).map(|b| &b.kind) {
                                    Some(Kind::Array(items)) if i < items.len() => Some(items[i].clone()),
                                    Some(Kind::Typed(t)) if t.is_array() && i < t.len() => Some(t.get(i)),
                                    Some(Kind::Arguments(items)) if i < items.len() => Some(items[i].clone()),
                                    _ => None,
                                }
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };
                    match fast {
                        Some(v) => put(&mut r!(dst), v),
                        None => slow!(),
                    }
                }
                Op::SetElem { obj, key, src } => {
                    let done = match (&r!(obj), &r!(key)) {
                        (Value::Object(o), Value::Number(n)) => {
                            let i = *n as usize;
                            if i as f64 == *n {
                                let mut b = o.borrow_mut();
                                let frozen = b.flags & FROZEN != 0;
                                let appendable = b.flags & EXTENSIBLE != 0 && b.props.is_empty();
                                match &mut b.kind {
                                    Kind::Array(items) if !frozen && i < items.len() => {
                                        let v = r!(src).clone();
                                        let old = core::mem::replace(&mut items[i], v);
                                        drop(b);
                                        drop(old);
                                        true
                                    }
                                    Kind::Array(items) if !frozen && i == items.len() && appendable => {
                                        let v = r!(src).clone();
                                        items.push(v);
                                        true
                                    }
                                    _ => false,
                                }
                            } else {
                                false
                            }
                        }
                        _ => false,
                    };
                    if !done {
                        slow!();
                    }
                }
                Op::Add { dst, a, b } => {
                    if let (Value::Number(x), Value::Number(y)) = (&r!(a), &r!(b)) {
                        let v = Value::Number(x + y);
                        put(&mut r!(dst), v);
                    } else {
                        slow!();
                    }
                }
                Op::AddInt { dst, a, value } => {
                    if let Value::Number(x) = &r!(a) {
                        let v = Value::Number(x + value as f64);
                        put(&mut r!(dst), v);
                    } else {
                        slow!();
                    }
                }
                Op::Sub { dst, a, b } => {
                    if let (Value::Number(x), Value::Number(y)) = (&r!(a), &r!(b)) {
                        let v = Value::Number(x - y);
                        put(&mut r!(dst), v);
                    } else {
                        slow!();
                    }
                }
                Op::Mul { dst, a, b } => {
                    if let (Value::Number(x), Value::Number(y)) = (&r!(a), &r!(b)) {
                        let v = Value::Number(x * y);
                        put(&mut r!(dst), v);
                    } else {
                        slow!();
                    }
                }
                Op::Div { dst, a, b } => {
                    if let (Value::Number(x), Value::Number(y)) = (&r!(a), &r!(b)) {
                        let v = Value::Number(x / y);
                        put(&mut r!(dst), v);
                    } else {
                        slow!();
                    }
                }
                Op::Mod { dst, a, b } => {
                    if let (Value::Number(x), Value::Number(y)) = (&r!(a), &r!(b)) {
                        let v = Value::Number(crate::number::modulo(*x, *y));
                        put(&mut r!(dst), v);
                    } else {
                        slow!();
                    }
                }
                Op::This { dst } => match self.frame_this() {
                    Some(t) => put(&mut r!(dst), t),
                    None => slow!(),
                },
                Op::Inc { dst, src } => {
                    if let Value::Number(n) = &r!(src) {
                        let v = Value::Number(n + 1.0);
                        put(&mut r!(dst), v);
                    } else {
                        slow!();
                    }
                }
                Op::Dec { dst, src } => {
                    if let Value::Number(n) = &r!(src) {
                        let v = Value::Number(n - 1.0);
                        put(&mut r!(dst), v);
                    } else {
                        slow!();
                    }
                }
                Op::StrictEq { dst, a, b } => {
                    let v = strict_equals(&r!(a), &r!(b));
                    put(&mut r!(dst), Value::Bool(v));
                }
                Op::StrictNe { dst, a, b } => {
                    let v = strict_equals(&r!(a), &r!(b));
                    put(&mut r!(dst), Value::Bool(!v));
                }
                Op::Not { dst, src } => {
                    let v = !truthy(&r!(src));
                    put(&mut r!(dst), Value::Bool(v));
                }
                Op::Compare { dst, a, b, cmp } => {
                    if let (Value::Number(x), Value::Number(y)) = (&r!(a), &r!(b)) {
                        let v = compare_numbers(*x, *y, cmp);
                        put(&mut r!(dst), Value::Bool(v));
                    } else {
                        slow!();
                    }
                }
                Op::Jump { to } => {
                    if (to as usize) < pc {
                        step!();
                    }
                    pc = to as usize;
                }
                Op::JumpIf { cond, to } => {
                    if truthy(&r!(cond)) {
                        if (to as usize) < pc {
                            step!();
                        }
                        pc = to as usize;
                    }
                }
                Op::JumpIfNot { cond, to } => {
                    if !truthy(&r!(cond)) {
                        if (to as usize) < pc {
                            step!();
                        }
                        pc = to as usize;
                    }
                }
                Op::JumpIfNotCompare { a, b, cmp, to } => {
                    if let (Value::Number(x), Value::Number(y)) = (&r!(a), &r!(b)) {
                        if !compare_numbers(*x, *y, cmp) {
                            pc = to as usize;
                        }
                    } else {
                        slow!();
                    }
                }
                Op::JumpIfNotCompareInt { a, value, cmp, to } => {
                    if let Value::Number(x) = &r!(a) {
                        if !compare_numbers(*x, value as f64, cmp) {
                            pc = to as usize;
                        }
                    } else {
                        slow!();
                    }
                }
                Op::JumpIfCompare { a, b, cmp, to } => {
                    if let (Value::Number(x), Value::Number(y)) = (&r!(a), &r!(b)) {
                        if compare_numbers(*x, *y, cmp) {
                            if (to as usize) < pc {
                                step!();
                            }
                            pc = to as usize;
                        }
                    } else {
                        slow!();
                    }
                }
                Op::JumpIfCompareInt { a, value, cmp, to } => {
                    if let Value::Number(x) = &r!(a) {
                        if compare_numbers(*x, value as f64, cmp) {
                            if (to as usize) < pc {
                                step!();
                            }
                            pc = to as usize;
                        }
                    } else {
                        slow!();
                    }
                }
                Op::In { dst, key, obj } => {
                    let quick = match (&r!(key), &r!(obj)) {
                        (Value::Number(n), Value::Object(o)) => match peek(o).map(|b| &b.kind) {
                            Some(Kind::Array(items)) => *n >= 0.0 && (*n as usize) < items.len() && *n as usize as f64 == *n,
                            _ => false,
                        },
                        _ => false,
                    };
                    if quick {
                        put(&mut r!(dst), Value::Bool(true));
                    } else {
                        slow!();
                    }
                }
                Op::Call { dst, func, this, args, argc } => {
                    // A script's plain function: a new frame, here.
                    let plain = match &r!(func) {
                        Value::Object(fo) => {
                            match peek(fo).map(|b| &b.kind) {
                                Some(Kind::Function(Func::Script(c))) if c.code.flags & (CLASS_CONSTRUCTOR | GENERATOR | ASYNC) == 0 => {
                                    let (this_v, nt) = if c.code.is(ARROW) {
                                        (c.this.clone().unwrap_or(Value::Undefined), c.new_target().unwrap_or(Value::Undefined))
                                    } else {
                                        (if this == NO_REG { Value::Undefined } else { r!(this).clone() }, Value::Undefined)
                                    };
                                    Some((c.code.clone(), c.env.clone(), this_v, nt, c.home(), fo.clone()))
                                }
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    match plain {
                        Some((callee_code, env, this_v, nt, home, fo)) => {
                            step!();
                            save!();
                            let args_at = base + args as usize;
                            let restore = self.stack.len();
                            if let Err(e) = self.push_frame(callee_code, env, Some(fo), Some(this_v), nt, home, args_at, argc as usize, dst, 0, restore) {
                                break 'dispatch e;
                            }
                            reload!();
                        }
                        None => slow!(),
                    }
                }
                Op::Return { src } => {
                    let mut value = core::mem::replace(&mut r!(src), Value::Undefined);
                    let len = self.frames.len();
                    let frame = self.frames.as_mut_ptr().add(len - 1);
                    if (*frame).flags & F_CONSTRUCT != 0 && !value.is_object() {
                        match &(*frame).this {
                            Some(t) => value = t.clone(),
                            None => throw!(self.error("ReferenceError", "Must call super constructor in derived class before accessing 'this' or returning from derived constructor")),
                        }
                    }
                    let (restore, ret, flags) = ((*frame).restore, (*frame).ret, (*frame).flags);
                    // The frame goes where it is (not moved out first).
                    self.frames.set_len(len - 1);
                    core::ptr::drop_in_place(frame);
                    self.truncate_stack(restore);
                    if flags & F_ENTRY != 0 {
                        return Ok(Exit::Return(value));
                    }
                    reload!();
                    if ret != NO_REG {
                        put(&mut r!(ret), value);
                    }
                }
                _ => slow!(),
            }
        };
        match self.unwind(exc, entry) {
            Ok(()) => reload!(),
            Err(exc) => return Err(exc),
        }
        } }
    }

    /// The instructions the loop in `run_loop` leaves to this, and the
    /// slow paths of those it does itself: out of line, so the loop stays
    /// small enough for its state to stay in registers. `pc` is past the
    /// instruction.
    #[inline(never)]
    #[allow(unused_assignments)]
    unsafe fn exec(&mut self, op: *const Op, pc: usize, base: usize, code_ptr: *const FunctionCode) -> Flow {
        let mut pc = pc;
        let mut base = base;
        let mut code_ptr = code_ptr;
        // Whether the running frame changed (a call, a return).
        let mut reloaded = false;
        macro_rules! reload {
            () => {{
                let f = self.frames.last().unwrap();
                code_ptr = Rc::as_ptr(&f.code);
                pc = f.pc;
                base = f.base;
                reloaded = true;
            }};
        }
        macro_rules! code {
            () => {
                (&*code_ptr)
            };
        }
        macro_rules! save {
            () => {
                self.frames.last_mut().unwrap().pc = pc;
            };
        }
        macro_rules! r {
            ($r:expr) => {
                *self.stack.as_mut_ptr().add({
                    let at = base + $r as usize;
                    debug_assert!(at < self.stack.len());
                    at
                })
            };
        }
        macro_rules! finish {
            () => {{
                if reloaded {
                    save!();
                    Flow::Reload
                } else {
                    Flow::Next(pc)
                }
            }};
        }
        macro_rules! throw {
            ($e:expr) => {{
                let exc: Value = $e;
                save!();
                return Flow::Throw(exc);
            }};
        }
        macro_rules! tri {
            ($e:expr) => {
                match $e {
                    Ok(v) => v,
                    Err(exc) => throw!(exc),
                }
            };
        }
        macro_rules! step {
            () => {
                self.steps += 1;
                if self.steps > self.max_steps {
                    throw!(self.error("RangeError", "the script ran for too long, so it was stopped"));
                }
                if self.gc.pending.get() {
                    save!();
                    self.collect_garbage();
                }
            };
        }
        // SAFETY: as in `run_loop`.
        #[allow(unused_unsafe)]
        unsafe {
            match *op {
                Op::Mov { dst, src } => {
                    let v = r!(src).clone();
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::Const { dst, idx } => {
                    { let v__ = code!().consts[idx as usize].clone(); put(&mut r!(dst), v__); }
                }
                Op::Int { dst, value } => { let v__ = Value::Number(value as f64); put(&mut r!(dst), v__); }
                Op::Undef { dst } => { let v__ = Value::Undefined; put(&mut r!(dst), v__); }
                Op::Null { dst } => { let v__ = Value::Null; put(&mut r!(dst), v__); }
                Op::Bool { dst, value } => { let v__ = Value::Bool(value); put(&mut r!(dst), v__); }
                Op::This { dst } => {
                    let this = self.frame_this();
                    match this {
                        Some(t) => { let v__ = t; put(&mut r!(dst), v__); }
                        None => throw!(self.error("ReferenceError", "Must call super constructor in derived class before accessing 'this' or returning from derived constructor")),
                    }
                }
                Op::NewTarget { dst } => {
                    let nt = self.frames.last().unwrap().new_target.clone();
                    { let v__ = nt; put(&mut r!(dst), v__); }
                }
                Op::Callee { dst } => {
                    let c = self.frames.last().unwrap().callee.clone();
                    { let v__ = c.map_or(Value::Undefined, Value::Object); put(&mut r!(dst), v__); }
                }
                Op::Arguments { dst } => {
                    let v = self.make_arguments();
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::Rest { dst, from } => {
                    let rest: Vec<Value> = self.frames.last().unwrap().args.iter().skip(from as usize).cloned().collect();
                    { let v__ = self.array(rest); put(&mut r!(dst), v__); }
                }
                Op::GlobalObject { dst } => { let v__ = Value::Object(self.global.clone()); put(&mut r!(dst), v__); }

                Op::PushEnv { size } => {
                    let f = self.frames.last_mut().unwrap();
                    let parent = f.env.take();
                    let env = EnvData::new(size as usize, parent);
                    self.gc.track_env(&env);
                    self.frames.last_mut().unwrap().env = Some(env);
                }
                Op::PopEnv => {
                    let f = self.frames.last_mut().unwrap();
                    f.env = f.env.as_ref().and_then(|e| e.parent.clone());
                }
                Op::CopyEnv => {
                    let f = self.frames.last_mut().unwrap();
                    if let Some(e) = &f.env {
                        let copy = e.copy();
                        f.env = Some(copy);
                    }
                }
                Op::GetEnv { dst, depth, slot } => {
                    let v = {
                        let f = self.frames.last().unwrap();
                        let mut env = f.env.as_ref();
                        for _ in 0..depth {
                            env = env.and_then(|e| e.parent.as_ref());
                        }
                        env.map_or(Value::Undefined, |e| e.get(slot as usize))
                    };
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::SetEnv { src, depth, slot } => {
                    let v = r!(src).clone();
                    let f = self.frames.last().unwrap();
                    let mut env = f.env.as_ref();
                    for _ in 0..depth {
                        env = env.and_then(|e| e.parent.as_ref());
                    }
                    if let Some(e) = env {
                        e.set(slot as usize, v);
                    }
                }

                Op::GetGlobal { dst, ic } => {
                    let c = code!().ics[ic as usize].cache.get();
                    let fast = if c.kind == CACHE_LEX {
                        let lex = self.global_lex.borrow();
                        (lex.props.shape_id() == c.lex_shape).then(|| lex.props.value(c.slot as usize).clone())
                    } else if c.kind == CACHE_OWN {
                        let lex_shape = self.global_lex.borrow().props.shape_id();
                        let g = self.global.borrow();
                        (c.lex_shape == lex_shape && g.props.shape_id() == c.shape).then(|| g.props.value(c.slot as usize).clone())
                    } else {
                        None
                    };
                    let v = match fast {
                        Some(v) => v,
                        None => tri!(self.get_global(code!(), ic, false)),
                    };
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::TypeofGlobal { dst, ic } => {
                    let v = tri!(self.get_global(code!(), ic, true));
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::SetGlobal { src, ic } => {
                    let c = code!().ics[ic as usize].cache.get();
                    if c.kind == CACHE_LEX {
                        let mut lex = self.global_lex.borrow_mut();
                        if lex.props.shape_id() == c.lex_shape {
                            let v = self.stack[base + src as usize].clone();
                            *lex.props.value_mut(c.slot as usize) = v;
                            return finish!();
                        }
                    }
                    let v = r!(src).clone();
                    save!();
                    tri!(self.set_global(code!(), ic, v));
                }
                Op::GetLex { dst, slot } => {
                    // SAFETY: the global scope is only ever borrowed for a
                    // moment (as here), never across instructions.
                    let v = match &(*self.global_lex.0.as_ptr()).props {
                        Props::Shaped { values, .. } => match values.get(slot as usize) {
                            Some(v) => v.clone(),
                            None => Value::Undefined,
                        },
                        Props::Dict(_) => Value::Undefined,
                    };
                    put(&mut r!(dst), v);
                }
                Op::SetLex { src, slot } => {
                    let v = r!(src).clone();
                    // SAFETY: as for GetLex; what was there is dropped after.
                    let old = match &mut (*self.global_lex.0.as_ptr()).props {
                        Props::Shaped { values, .. } => values.get_mut(slot as usize).map(|s| core::mem::replace(s, v)),
                        Props::Dict(_) => None,
                    };
                    drop(old);
                }
                Op::DeclareLex { src, ic, kind } => {
                    let v = r!(src).clone();
                    let key = code!().ics[ic as usize].key.clone();
                    let flags = if kind == 1 { shape::ENUMERABLE } else { shape::WRITABLE | shape::ENUMERABLE };
                    let mut lex = self.global_lex.borrow_mut();
                    match lex.props.find(&key) {
                        Some((slot, _)) => *lex.props.value_mut(slot) = v,
                        None => lex.define_own(key, v, flags),
                    }
                }
                Op::DeclareVars { idx } => {
                    let names = match &code!().consts[idx as usize] {
                        Value::Object(o) => match &o.borrow().kind {
                            Kind::Array(items) => items.clone(),
                            _ => Vec::new(),
                        },
                        _ => Vec::new(),
                    };
                    for name in names {
                        if let Value::String(s) = name {
                            let key = PropKey::from_js(&s);
                            let exists = self.global.borrow().props.find(&key).is_some();
                            if !exists {
                                self.global.borrow_mut().define_own(key, Value::Undefined, shape::WRITABLE | shape::ENUMERABLE);
                            }
                        }
                    }
                }

                Op::GetProp { dst, obj, ic } => {
                    let entry_ic = &code!().ics[ic as usize];
                    let c = entry_ic.cache.get();
                    let fast = match &r!(obj) {
                        Value::Object(o) => {
                            let b = o.borrow();
                            if entry_ic.is_length && let Kind::Array(items) = &b.kind {
                                Some(Value::Number(items.len() as f64))
                            } else if c.shape != 0 && b.props.shape_id() == c.shape {
                                match c.kind {
                                    CACHE_OWN => Some(b.props.value(c.slot as usize).clone()),
                                    CACHE_PROTO if c.epoch == PROTO_EPOCH.load(core::sync::atomic::Ordering::Relaxed) => {
                                        let holder = entry_ic.holder.borrow();
                                        holder.as_ref().map(|h| h.borrow().props.value(c.slot as usize).clone())
                                    }
                                    _ => None,
                                }
                            } else {
                                None
                            }
                        }
                        Value::String(s) => {
                            if entry_ic.is_length {
                                Some(Value::Number(s.len16() as f64))
                            } else if c.shape == STRING_SHAPE && c.kind == CACHE_PROTO && c.epoch == PROTO_EPOCH.load(core::sync::atomic::Ordering::Relaxed) {
                                let holder = entry_ic.holder.borrow();
                                holder.as_ref().map(|h| h.borrow().props.value(c.slot as usize).clone())
                            } else {
                                None
                            }
                        }
                        _ => None,
                    };
                    match fast {
                        Some(v) => { let v__ = v; put(&mut r!(dst), v__); }
                        None => {
                            let target = r!(obj).clone();
                            save!();
                            let v = tri!(self.get_prop_slow(code!(), ic, &target));
                            { let v__ = v; put(&mut r!(dst), v__); }
                        }
                    }
                }
                Op::SetProp { obj, src, ic } => {
                    let entry_ic = &code!().ics[ic as usize];
                    let c = entry_ic.cache.get();
                    let done = if let Value::Object(o) = &r!(obj) {
                        let mut b = o.borrow_mut();
                        if c.shape != 0 && b.props.shape_id() == c.shape && b.flags & (FROZEN | IS_PROTO) == 0 {
                            match c.kind {
                                CACHE_OWN => {
                                    let v = self.stack[base + src as usize].clone();
                                    let old = core::mem::replace(b.props.value_mut(c.slot as usize), v);
                                    drop(b);
                                    drop(old);
                                    true
                                }
                                CACHE_ADD if b.flags & EXTENSIBLE != 0 && c.epoch == PROTO_EPOCH.load(core::sync::atomic::Ordering::Relaxed) => {
                                    let next = entry_ic.next.borrow().clone();
                                    match (next, &mut b.props) {
                                        (Some(next), Props::Shaped { shape, values }) => {
                                            let v = self.stack[base + src as usize].clone();
                                            *shape = next;
                                            values.push(v);
                                            debug_assert_eq!(shape.len(), values.len(), "IC add (set)");
                                            true
                                        }
                                        _ => false,
                                    }
                                }
                                _ => false,
                            }
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !done {
                        let target = r!(obj).clone();
                        let v = r!(src).clone();
                        save!();
                        tri!(self.set_prop_slow(code!(), ic, &target, v));
                    }
                }
                Op::InitProp { obj, src, ic } => {
                    let entry_ic = &code!().ics[ic as usize];
                    let c = entry_ic.cache.get();
                    let v = r!(src).clone();
                    let Value::Object(o) = r!(obj).clone() else { return finish!() };
                    let mut b = o.borrow_mut();
                    let fast = c.kind == CACHE_ADD && b.props.shape_id() == c.shape;
                    if fast && let Some(next) = entry_ic.next.borrow().clone()
                        && let Props::Shaped { shape, values } = &mut b.props
                    {
                        *shape = next;
                        values.push(v);
                        debug_assert_eq!(shape.len(), values.len(), "IC add (init)");
                        return finish!();
                    }
                    let before = b.props.shape_id();
                    let before_len = match &b.props {
                        Props::Shaped { shape, .. } => shape.len(),
                        Props::Dict(_) => 0,
                    };
                    b.define_own(entry_ic.key.clone(), v, shape::DEFAULT);
                    // Cached as an add only if it added one (not if the key
                    // was there already, as after a spread: `{...a, x}`).
                    if let Props::Shaped { shape, values } = &b.props
                        && before != 0
                        && shape.len() == before_len + 1
                        && values.len() == shape.len()
                    {
                        entry_ic.cache.set(Cache { shape: before, slot: (values.len() - 1) as u32, kind: CACHE_ADD, ..Default::default() });
                        *entry_ic.next.borrow_mut() = Some(shape.clone());
                    }
                }
                Op::GetElem { dst, obj, key } => {
                    let fast = match (&r!(obj), &r!(key)) {
                        (Value::Object(o), Value::Number(n)) => {
                            let i = *n as usize;
                            if i as f64 == *n {
                                let b = o.borrow();
                                match &b.kind {
                                    Kind::Array(items) if i < items.len() => Some(items[i].clone()),
                                    Kind::Typed(t) if t.is_array() && i < t.len() => Some(t.get(i)),
                                    Kind::Arguments(items) if i < items.len() => Some(items[i].clone()),
                                    _ => None,
                                }
                            } else {
                                None
                            }
                        }
                        (Value::String(s), Value::Number(n)) => {
                            let i = *n as usize;
                            if i as f64 == *n && i < s.len16() { s.char_at(i).map(Value::String) } else { None }
                        }
                        _ => None,
                    };
                    match fast {
                        Some(v) => { let v__ = v; put(&mut r!(dst), v__); }
                        None => {
                            let (target, k) = (r!(obj).clone(), r!(key).clone());
                            save!();
                            let key = tri!(self.to_property_key(&k));
                            let v = tri!(self.get_key(&target, &key));
                            { let v__ = v; put(&mut r!(dst), v__); }
                        }
                    }
                }
                Op::SetElem { obj, key, src } => {
                    let done = match (&r!(obj), &r!(key)) {
                        (Value::Object(o), Value::Number(n)) => {
                            let i = *n as usize;
                            if i as f64 == *n {
                                let mut b = o.borrow_mut();
                                let frozen = b.flags & FROZEN != 0;
                                let appendable = b.flags & EXTENSIBLE != 0 && b.props.is_empty();
                                match &mut b.kind {
                                    Kind::Array(items) if !frozen && i < items.len() => {
                                        let v = self.stack[base + src as usize].clone();
                                        items[i] = v;
                                        true
                                    }
                                    Kind::Array(items) if !frozen && i == items.len() && appendable => {
                                        let v = self.stack[base + src as usize].clone();
                                        items.push(v);
                                        true
                                    }
                                    Kind::Typed(t) if t.is_array() && i < t.len() && !t.kind.is_bigint() => {
                                        if let Value::Number(v) = self.stack[base + src as usize] {
                                            t.set(i, &Value::Number(v));
                                            true
                                        } else {
                                            false
                                        }
                                    }
                                    _ => false,
                                }
                            } else {
                                false
                            }
                        }
                        _ => false,
                    };
                    if !done {
                        let (target, k, v) = (r!(obj).clone(), r!(key).clone(), r!(src).clone());
                        save!();
                        let key = tri!(self.to_property_key(&k));
                        let strict = code!().is(STRICT);
                        tri!(self.set_key(&target, key, v, strict));
                    }
                }
                Op::DeleteProp { dst, obj, ic } => {
                    let target = r!(obj).clone();
                    let key = code!().ics[ic as usize].key.clone();
                    save!();
                    let ok = tri!(self.delete_value(&target, &key, code!().is(STRICT)));
                    { let v__ = Value::Bool(ok); put(&mut r!(dst), v__); }
                }
                Op::DeleteElem { dst, obj, key } => {
                    let (target, k) = (r!(obj).clone(), r!(key).clone());
                    save!();
                    let key = tri!(self.to_property_key(&k));
                    let ok = tri!(self.delete_value(&target, &key, code!().is(STRICT)));
                    { let v__ = Value::Bool(ok); put(&mut r!(dst), v__); }
                }
                Op::In { dst, key, obj } => {
                    // An array's index, quickly.
                    let quick = match (&r!(key), &r!(obj)) {
                        (Value::Number(n), Value::Object(o)) => match &o.borrow().kind {
                            Kind::Array(items) => *n >= 0.0 && (*n as usize) < items.len() && *n as usize as f64 == *n,
                            _ => false,
                        },
                        _ => false,
                    };
                    if quick {
                        { let v__ = Value::Bool(true); put(&mut r!(dst), v__); }
                        return finish!();
                    }
                    let (k, target) = (r!(key).clone(), r!(obj).clone());
                    save!();
                    let Value::Object(o) = &target else {
                        let what = self.display(&target);
                        let key_text = self.display(&k);
                        throw!(self.error("TypeError", format!("Cannot use 'in' operator to search for '{key_text}' in {what}")));
                    };
                    let key = tri!(self.to_property_key(&k));
                    let has = tri!(self.has_key(o, &key));
                    { let v__ = Value::Bool(has); put(&mut r!(dst), v__); }
                }
                Op::DefineProp { obj, key, src, flags } => {
                    let (target, k, v) = (r!(obj).clone(), r!(key).clone(), r!(src).clone());
                    save!();
                    if let Value::Object(o) = &target {
                        let key = tri!(self.to_property_key(&k));
                        tri!(self.define_own_property(o, key, crate::interp::PropDesc::data(v, flags)));
                    }
                }
                Op::DefineAccessor { obj, key, func, setter, enumerable } => {
                    let (target, k, f) = (r!(obj).clone(), r!(key).clone(), r!(func).clone());
                    save!();
                    if let Value::Object(o) = &target {
                        let key = tri!(self.to_property_key(&k));
                        let (g, s) = if setter { (None, Some(f)) } else { (Some(f), None) };
                        self.define_accessor_key(o, key, g, s, enumerable);
                    }
                }
                Op::CopyProps { dst, src } => {
                    let (target, from) = (r!(dst).clone(), r!(src).clone());
                    save!();
                    if let Value::Object(o) = &target {
                        tri!(self.copy_data_properties(o, &from, &[]));
                    }
                }
                Op::ObjectRest { dst, src, keys, count } => {
                    let from = r!(src).clone();
                    let mut excluded = Vec::new();
                    save!();
                    for i in 0..count {
                        let k = r!(keys + i).clone();
                        excluded.push(tri!(self.to_property_key(&k)));
                    }
                    let o = self.object();
                    tri!(self.copy_data_properties(&o, &from, &excluded));
                    { let v__ = Value::Object(o); put(&mut r!(dst), v__); }
                }
                Op::SetProto { obj, proto } => {
                    let (target, p) = (r!(obj).clone(), r!(proto).clone());
                    if let Value::Object(o) = &target {
                        let p = match p {
                            Value::Object(p) => Some(Some(p)),
                            Value::Null => Some(None),
                            _ => None,
                        };
                        if let Some(p) = p {
                            save!();
                            tri!(self.set_prototype_of(o, p));
                        }
                    }
                }
                Op::GetSuper { dst, key } => {
                    let k = r!(key).clone();
                    save!();
                    let home = self.frames.last().unwrap().home.clone();
                    let this = self.frame_this();
                    let Some(this) = this else { throw!(self.error("ReferenceError", "Must call super constructor in derived class before accessing 'this' or returning from derived constructor")) };
                    let key = tri!(self.to_property_key(&k));
                    let proto = home.and_then(|h| h.borrow().proto.clone());
                    let v = match proto {
                        Some(p) => tri!(self.get_with(&p, &key, &this)),
                        None => Value::Undefined,
                    };
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::SetSuper { key, src } => {
                    let (k, v) = (r!(key).clone(), r!(src).clone());
                    save!();
                    let home = self.frames.last().unwrap().home.clone();
                    let this = self.frame_this();
                    let Some(this) = this else { throw!(self.error("ReferenceError", "Must call super constructor in derived class before accessing 'this' or returning from derived constructor")) };
                    let key = tri!(self.to_property_key(&k));
                    if let Some(p) = home.and_then(|h| h.borrow().proto.clone()) {
                        let ok = tri!(self.set_with(&p, key.clone(), v, &this));
                        if !ok && code!().is(STRICT) {
                            throw!(self.error("TypeError", format!("Cannot assign to read only property '{}' of object", key.display())));
                        }
                    }
                }
                Op::GetPrivate { dst, obj, name } => {
                    let (target, n) = (r!(obj).clone(), r!(name).clone());
                    save!();
                    let v = tri!(self.private_get(&target, &n));
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::SetPrivate { obj, name, src } => {
                    let (target, n, v) = (r!(obj).clone(), r!(name).clone(), r!(src).clone());
                    save!();
                    tri!(self.private_set(&target, &n, v));
                }
                Op::DefinePrivate { obj, name, src } => {
                    let (target, n, v) = (r!(obj).clone(), r!(name).clone(), r!(src).clone());
                    save!();
                    if let (Value::Object(o), Value::Symbol(s)) = (&target, &n) {
                        let key = PropKey::Sym(s.clone());
                        if o.borrow().props.find(&key).is_some() {
                            throw!(self.error("TypeError", "Cannot initialize private field twice on the same object"));
                        }
                        o.borrow_mut().define_own(key, v, shape::WRITABLE);
                    }
                }
                Op::HasPrivate { dst, obj, name } => {
                    let (target, n) = (r!(obj).clone(), r!(name).clone());
                    let Value::Object(o) = &target else { throw!(self.error("TypeError", "Cannot use 'in' operator to search for a private field in a non-object")) };
                    let has = matches!(&n, Value::Symbol(s) if o.borrow().props.find(&PropKey::Sym(s.clone())).is_some());
                    { let v__ = Value::Bool(has); put(&mut r!(dst), v__); }
                }
                Op::NewPrivate { dst, idx } => {
                    let desc = match &code!().consts[idx as usize] {
                        Value::String(s) => JsStr::from_string(format!("#{s}")),
                        _ => JsStr::empty(),
                    };
                    { let v__ = Value::Symbol(Sym::private(desc)); put(&mut r!(dst), v__); }
                }
                Op::DefinePrivateMethod { obj, name, func, kind } => {
                    let (target, n) = (r!(obj).clone(), r!(name).clone());
                    let f = if func == NO_REG { Value::Undefined } else { r!(func).clone() };
                    save!();
                    tri!(self.define_private_method(&target, &n, f, kind));
                }

                Op::Add { dst, a, b } => {
                    let v = match (&r!(a), &r!(b)) {
                        (Value::Number(x), Value::Number(y)) => Value::Number(x + y),
                        (Value::String(x), Value::String(y)) => Value::String(JsStr::concat(x, y)),
                        (x, y) => {
                            let (x, y) = (x.clone(), y.clone());
                            save!();
                            tri!(self.add(&x, &y))
                        }
                    };
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::AddInt { dst, a, value } => {
                    let v = match &r!(a) {
                        Value::Number(x) => Value::Number(x + value as f64),
                        x => {
                            let x = x.clone();
                            save!();
                            tri!(self.add(&x, &Value::Number(value as f64)))
                        }
                    };
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::Sub { dst, a, b } => arith!(self, r, a, b, dst, |x: f64, y: f64| x - y, save, throw, tri, "-"),
                Op::Mul { dst, a, b } => arith!(self, r, a, b, dst, |x: f64, y: f64| x * y, save, throw, tri, "*"),
                Op::Div { dst, a, b } => arith!(self, r, a, b, dst, |x: f64, y: f64| x / y, save, throw, tri, "/"),
                Op::Mod { dst, a, b } => arith!(self, r, a, b, dst, crate::number::modulo, save, throw, tri, "%"),
                Op::Exp { dst, a, b } => arith!(self, r, a, b, dst, crate::number::pow, save, throw, tri, "**"),
                Op::BitAnd { dst, a, b } => int_op!(self, r, a, b, dst, |x: i32, y: i32| (x & y) as f64, save, throw, tri, "&"),
                Op::BitOr { dst, a, b } => int_op!(self, r, a, b, dst, |x: i32, y: i32| (x | y) as f64, save, throw, tri, "|"),
                Op::BitXor { dst, a, b } => int_op!(self, r, a, b, dst, |x: i32, y: i32| (x ^ y) as f64, save, throw, tri, "^"),
                Op::Shl { dst, a, b } => int_op!(self, r, a, b, dst, |x: i32, y: i32| x.wrapping_shl(y as u32 & 31) as f64, save, throw, tri, "<<"),
                Op::Shr { dst, a, b } => int_op!(self, r, a, b, dst, |x: i32, y: i32| (x >> (y as u32 & 31)) as f64, save, throw, tri, ">>"),
                Op::UShr { dst, a, b } => int_op!(self, r, a, b, dst, |x: i32, y: i32| ((x as u32) >> (y as u32 & 31)) as f64, save, throw, tri, ">>>"),
                Op::Eq { dst, a, b } => {
                    let v = match (&r!(a), &r!(b)) {
                        (Value::Number(x), Value::Number(y)) => x == y,
                        (x, y) => {
                            let (x, y) = (x.clone(), y.clone());
                            save!();
                            tri!(self.loose_equals(&x, &y))
                        }
                    };
                    { let v__ = Value::Bool(v); put(&mut r!(dst), v__); }
                }
                Op::Ne { dst, a, b } => {
                    let v = match (&r!(a), &r!(b)) {
                        (Value::Number(x), Value::Number(y)) => x == y,
                        (x, y) => {
                            let (x, y) = (x.clone(), y.clone());
                            save!();
                            tri!(self.loose_equals(&x, &y))
                        }
                    };
                    { let v__ = Value::Bool(!v); put(&mut r!(dst), v__); }
                }
                Op::StrictEq { dst, a, b } => {
                    let v = strict_equals(&r!(a), &r!(b));
                    { let v__ = Value::Bool(v); put(&mut r!(dst), v__); }
                }
                Op::StrictNe { dst, a, b } => {
                    let v = strict_equals(&r!(a), &r!(b));
                    { let v__ = Value::Bool(!v); put(&mut r!(dst), v__); }
                }
                Op::Compare { dst, a, b, cmp } => {
                    let v = match (&r!(a), &r!(b)) {
                        (Value::Number(x), Value::Number(y)) => compare_numbers(*x, *y, cmp),
                        (x, y) => {
                            let (x, y) = (x.clone(), y.clone());
                            save!();
                            tri!(self.compare(&x, &y, cmp))
                        }
                    };
                    { let v__ = Value::Bool(v); put(&mut r!(dst), v__); }
                }
                Op::InstanceOf { dst, a, b } => {
                    let (x, y) = (r!(a).clone(), r!(b).clone());
                    save!();
                    let v = tri!(self.instance_of(&x, &y));
                    { let v__ = Value::Bool(v); put(&mut r!(dst), v__); }
                }
                Op::Neg { dst, src } => {
                    let v = match &r!(src) {
                        Value::Number(n) => Value::Number(-n),
                        x => {
                            let x = x.clone();
                            save!();
                            match tri!(self.to_numeric(&x)) {
                                Value::BigInt(b) => Value::BigInt(Rc::new(b.neg())),
                                Value::Number(n) => Value::Number(-n),
                                _ => Value::Undefined,
                            }
                        }
                    };
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::Plus { dst, src } => {
                    let v = match &r!(src) {
                        Value::Number(n) => *n,
                        x => {
                            let x = x.clone();
                            save!();
                            tri!(self.to_number(&x))
                        }
                    };
                    { let v__ = Value::Number(v); put(&mut r!(dst), v__); }
                }
                Op::Not { dst, src } => {
                    let v = !truthy(&r!(src));
                    { let v__ = Value::Bool(v); put(&mut r!(dst), v__); }
                }
                Op::BitNot { dst, src } => {
                    let v = match &r!(src) {
                        Value::Number(n) => Value::Number(!crate::number::to_int32(*n) as f64),
                        x => {
                            let x = x.clone();
                            save!();
                            match tri!(self.to_numeric(&x)) {
                                Value::BigInt(b) => Value::BigInt(Rc::new(b.not())),
                                Value::Number(n) => Value::Number(!crate::number::to_int32(n) as f64),
                                _ => Value::Undefined,
                            }
                        }
                    };
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::Typeof { dst, src } => {
                    let t = type_of(&r!(src));
                    { let v__ = Value::String(self.type_name(t)); put(&mut r!(dst), v__); }
                }
                Op::Inc { dst, src } | Op::Dec { dst, src } => {
                    let delta = if matches!(*op, Op::Inc { .. }) { 1.0 } else { -1.0 };
                    let v = match &r!(src) {
                        Value::Number(n) => Value::Number(n + delta),
                        x => {
                            let x = x.clone();
                            save!();
                            match tri!(self.to_numeric(&x)) {
                                Value::BigInt(b) => Value::BigInt(Rc::new(b.add(&crate::bigint::BigInt::from_i64(delta as i64)))),
                                Value::Number(n) => Value::Number(n + delta),
                                _ => Value::Undefined,
                            }
                        }
                    };
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::ToNumeric { dst, src } => {
                    if !matches!(r!(src), Value::Number(_)) {
                        let x = r!(src).clone();
                        save!();
                        let v = tri!(self.to_numeric(&x));
                        { let v__ = v; put(&mut r!(dst), v__); }
                    } else if dst != src {
                        let v = r!(src).clone();
                        { let v__ = v; put(&mut r!(dst), v__); }
                    }
                }
                Op::ToPropertyKey { dst, src } => {
                    let x = r!(src).clone();
                    if !matches!(x, Value::String(_) | Value::Symbol(_) | Value::Number(_)) {
                        save!();
                        let key = tri!(self.to_property_key(&x));
                        { let v__ = key.to_value(); put(&mut r!(dst), v__); }
                    } else if dst != src {
                        { let v__ = x; put(&mut r!(dst), v__); }
                    }
                }
                Op::Concat { dst, start, count } => {
                    let mut text = String::new();
                    save!();
                    for i in 0..count {
                        let v = r!(start + i).clone();
                        match &v {
                            Value::String(s) => text.push_str(s),
                            other => {
                                let s = tri!(self.to_string(other));
                                text.push_str(&s);
                            }
                        }
                    }
                    { let v__ = Value::String(JsStr::from_string(text)); put(&mut r!(dst), v__); }
                }

                Op::Jump { to } => {
                    if (to as usize) < pc {
                        step!();
                    }
                    pc = to as usize;
                }
                Op::JumpIf { cond, to } => {
                    if truthy(&r!(cond)) {
                        if (to as usize) < pc {
                            step!();
                        }
                        pc = to as usize;
                    }
                }
                Op::JumpIfNot { cond, to } => {
                    if !truthy(&r!(cond)) {
                        if (to as usize) < pc {
                            step!();
                        }
                        pc = to as usize;
                    }
                }
                Op::JumpIfNullish { src, to } => {
                    if r!(src).is_nullish() {
                        pc = to as usize;
                    }
                }
                Op::JumpIfNotNullish { src, to } => {
                    if !r!(src).is_nullish() {
                        pc = to as usize;
                    }
                }
                Op::JumpIfUndefined { src, to } => {
                    if r!(src).is_undefined() {
                        pc = to as usize;
                    }
                }
                Op::JumpIfNotUndefined { src, to } => {
                    if !r!(src).is_undefined() {
                        pc = to as usize;
                    }
                }
                Op::JumpIfNotCompare { a, b, cmp, to } => {
                    let v = match (&r!(a), &r!(b)) {
                        (Value::Number(x), Value::Number(y)) => compare_numbers(*x, *y, cmp),
                        (x, y) => {
                            let (x, y) = (x.clone(), y.clone());
                            save!();
                            tri!(self.compare(&x, &y, cmp))
                        }
                    };
                    if !v {
                        pc = to as usize;
                    }
                }
                Op::JumpIfNotCompareInt { a, value, cmp, to } => {
                    let v = match &r!(a) {
                        Value::Number(x) => compare_numbers(*x, value as f64, cmp),
                        x => {
                            let x = x.clone();
                            save!();
                            tri!(self.compare(&x, &Value::Number(value as f64), cmp))
                        }
                    };
                    if !v {
                        pc = to as usize;
                    }
                }
                Op::JumpIfCompare { a, b, cmp, to } => {
                    let v = match (&r!(a), &r!(b)) {
                        (Value::Number(x), Value::Number(y)) => compare_numbers(*x, *y, cmp),
                        (x, y) => {
                            let (x, y) = (x.clone(), y.clone());
                            save!();
                            tri!(self.compare(&x, &y, cmp))
                        }
                    };
                    if v {
                        if (to as usize) < pc {
                            step!();
                        }
                        pc = to as usize;
                    }
                }
                Op::JumpIfCompareInt { a, value, cmp, to } => {
                    let v = match &r!(a) {
                        Value::Number(x) => compare_numbers(*x, value as f64, cmp),
                        x => {
                            let x = x.clone();
                            save!();
                            tri!(self.compare(&x, &Value::Number(value as f64), cmp))
                        }
                    };
                    if v {
                        if (to as usize) < pc {
                            step!();
                        }
                        pc = to as usize;
                    }
                }
                Op::JumpIfInt { src, value, to } => {
                    if matches!(r!(src), Value::Number(n) if n == value as f64) {
                        pc = to as usize;
                    }
                }

                Op::Call { dst, func, this, args, argc } => {
                    step!();
                    // A script's plain function: a new frame, here.
                    if let Value::Object(fo) = &r!(func) {
                        let plain = {
                            let b = fo.borrow();
                            match &b.kind {
                                Kind::Function(Func::Script(c)) if c.code.flags & (CLASS_CONSTRUCTOR | GENERATOR | ASYNC) == 0 => {
                                    let (this_v, nt) = if c.code.is(ARROW) {
                                        (c.this.clone().unwrap_or(Value::Undefined), c.new_target().unwrap_or(Value::Undefined))
                                    } else {
                                        (if this == NO_REG { Value::Undefined } else { r!(this).clone() }, Value::Undefined)
                                    };
                                    Some((c.code.clone(), c.env.clone(), this_v, nt, c.home()))
                                }
                                _ => None,
                            }
                        };
                        if let Some((callee_code, env, this_v, nt, home)) = plain {
                            let fo = fo.clone();
                            save!();
                            let args_at = base + args as usize;
                            let restore = self.stack.len();
                            tri!(self.push_frame(callee_code, env, Some(fo), Some(this_v), nt, home, args_at, argc as usize, dst, 0, restore));
                            reload!();
                            return finish!();
                        }
                    }
                    let callee = r!(func).clone();
                    let this_v = if this == NO_REG { Value::Undefined } else { r!(this).clone() };
                    save!();
                    let Value::Object(fo) = &callee else {
                        let what = self.callee_text(code!(), pc - 1, &callee);
                        throw!(self.error("TypeError", format!("{what} is not a function")));
                    };
                    // Function.prototype.call on a script's function: the
                    // arguments are in place, one register along.
                    if fo.same(&self.intrinsics.function_call) && argc > 0 {
                        let target = this_v.clone();
                        let new_this = r!(args).clone();
                        if let Some(done) = self.push_script_from(&target, new_this.clone(), base + args as usize + 1, argc as usize - 1, dst) {
                            tri!(done);
                            reload!();
                            return finish!();
                        }
                    }
                    // Function.prototype.call and apply, without recursion.
                    if fo.same(&self.intrinsics.function_call) || fo.same(&self.intrinsics.function_apply) {
                        let is_call = fo.same(&self.intrinsics.function_call);
                        let target = this_v.clone();
                        let (new_this, list) = if is_call {
                            let new_this = if argc > 0 { r!(args).clone() } else { Value::Undefined };
                            let list: Vec<Value> = (1..argc).map(|i| r!(args + i).clone()).collect();
                            (new_this, list)
                        } else {
                            let new_this = if argc > 0 { r!(args).clone() } else { Value::Undefined };
                            let arr = if argc > 1 { r!(args + 1).clone() } else { Value::Undefined };
                            let list = if arr.is_nullish() { Vec::new() } else { tri!(self.list_from_array_like(&arr)) };
                            (new_this, list)
                        };
                        if let Some(done) = self.try_push_script(&target, new_this.clone(), &list, dst) {
                            tri!(done);
                            reload!();
                            return finish!();
                        }
                        let v = tri!(self.call_function(&target, new_this, &list));
                        { let v__ = v; put(&mut r!(dst), v__); }
                        return finish!();
                    }
                    let v = tri!(self.call_from_regs(&callee, this_v, base + args as usize, argc as usize));
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::CallSpread { dst, func, this, args } => {
                    step!();
                    let callee = r!(func).clone();
                    let this_v = if this == NO_REG { Value::Undefined } else { r!(this).clone() };
                    let list = match &r!(args) {
                        Value::Object(o) => match &o.borrow().kind {
                            Kind::Array(items) => items.clone(),
                            _ => Vec::new(),
                        },
                        _ => Vec::new(),
                    };
                    save!();
                    if !callee.is_callable() {
                        let what = self.callee_text(code!(), pc - 1, &callee);
                        throw!(self.error("TypeError", format!("{what} is not a function")));
                    }
                    if let Some(done) = self.try_push_script(&callee, this_v.clone(), &list, dst) {
                        tri!(done);
                        reload!();
                        return finish!();
                    }
                    let v = tri!(self.call_function(&callee, this_v, &list));
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::New { dst, func, args, argc } => {
                    step!();
                    let callee = r!(func).clone();
                    save!();
                    // A script's constructor: a new frame, here.
                    let script = match &callee {
                        Value::Object(fo) => match &fo.borrow().kind {
                            Kind::Function(Func::Script(c)) if c.code.is(CONSTRUCTOR) => Some((fo.clone(), c.code.clone(), c.env.clone(), c.home(), c.fields())),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some((fo, ccode, env, home, fields)) = script {
                        let this = if ccode.is(DERIVED) {
                            None
                        } else {
                            let fallback = self.protos.object.clone();
                            let o = tri!(self.create_from_constructor(&callee, fallback));
                            if let Some(fields) = fields {
                                tri!(self.call_function(&Value::Object(fields), Value::Object(o.clone()), &[]));
                            }
                            Some(Value::Object(o))
                        };
                        let restore = self.stack.len();
                        tri!(self.push_frame(ccode, env, Some(fo), this, callee.clone(), home, base + args as usize, argc as usize, dst, F_CONSTRUCT, restore));
                        reload!();
                        return finish!();
                    }
                    let list: Vec<Value> = (0..argc).map(|i| r!(args + i).clone()).collect();
                    if !self.is_constructor(&callee) {
                        let what = self.callee_text(code!(), pc - 1, &callee);
                        throw!(self.error("TypeError", format!("{what} is not a constructor")));
                    }
                    let v = tri!(self.construct_with(&callee, &list, &callee));
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::NewSpread { dst, func, args } => {
                    step!();
                    let callee = r!(func).clone();
                    let list = match &r!(args) {
                        Value::Object(o) => match &o.borrow().kind {
                            Kind::Array(items) => items.clone(),
                            _ => Vec::new(),
                        },
                        _ => Vec::new(),
                    };
                    save!();
                    if !self.is_constructor(&callee) {
                        let what = self.callee_text(code!(), pc - 1, &callee);
                        throw!(self.error("TypeError", format!("{what} is not a constructor")));
                    }
                    let v = tri!(self.construct_with(&callee, &list, &callee));
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::SuperCall { dst, args, argc } => {
                    let list: Vec<Value> = (0..argc).map(|i| r!(args + i).clone()).collect();
                    save!();
                    let v = tri!(self.super_call(&list));
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::SuperCallSpread { dst, args } => {
                    let list = match &r!(args) {
                        Value::Object(o) => match &o.borrow().kind {
                            Kind::Array(items) => items.clone(),
                            _ => Vec::new(),
                        },
                        _ => Vec::new(),
                    };
                    save!();
                    let v = tri!(self.super_call(&list));
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::Return { src } => {
                    let mut value = core::mem::replace(&mut r!(src), Value::Undefined);
                    let len = self.frames.len();
                    let frame = self.frames.as_mut_ptr().add(len - 1);
                    if (*frame).flags & F_CONSTRUCT != 0 && !value.is_object() {
                        match &(*frame).this {
                            Some(t) => value = t.clone(),
                            None => throw!(self.error("ReferenceError", "Must call super constructor in derived class before accessing 'this' or returning from derived constructor")),
                        }
                    }
                    let (restore, ret, flags) = ((*frame).restore, (*frame).ret, (*frame).flags);
                    // The frame goes where it is (not moved out first).
                    self.frames.set_len(len - 1);
                    core::ptr::drop_in_place(frame);
                    self.truncate_stack(restore);
                    if flags & F_ENTRY != 0 {
                        return Flow::Exit(Exit::Return(value));
                    }
                    reload!();
                    if ret != NO_REG {
                        put(&mut r!(ret), value);
                    }
                }
                Op::Throw { src } => {
                    let v = r!(src).clone();
                    throw!(v);
                }
                Op::ThrowError { kind, msg } => {
                    let text = match &code!().consts[msg as usize] {
                        Value::String(s) => String::from(s.as_str()),
                        _ => String::new(),
                    };
                    let kind = ["TypeError", "ReferenceError", "SyntaxError", "RangeError"][kind as usize & 3];
                    throw!(self.error(kind, text));
                }

                Op::NewObject { dst } => {
                    let o = self.object();
                    self.gc_track(&o);
                    { let v__ = Value::Object(o); put(&mut r!(dst), v__); }
                }
                Op::NewArray { dst, start, count } => {
                    let items: Vec<Value> = (0..count).map(|i| r!(start + i).clone()).collect();
                    let a = self.array_obj(items);
                    self.gc_track(&a);
                    { let v__ = Value::Object(a); put(&mut r!(dst), v__); }
                }
                Op::ArrayPush { arr, src } => {
                    let v = r!(src).clone();
                    if let Value::Object(o) = &r!(arr)
                        && let Kind::Array(items) = &mut o.borrow_mut().kind
                    {
                        items.push(v);
                    }
                }
                Op::ArrayHole { arr } => {
                    if let Value::Object(o) = &r!(arr)
                        && let Kind::Array(items) = &mut o.borrow_mut().kind
                    {
                        items.push(Value::Undefined);
                    }
                }
                Op::ArraySpread { arr, src } => {
                    let (a, s) = (r!(arr).clone(), r!(src).clone());
                    save!();
                    let items = tri!(self.iterate(&s));
                    if let Value::Object(o) = &a
                        && let Kind::Array(list) = &mut o.borrow_mut().kind
                    {
                        list.extend(items);
                    }
                }
                Op::Closure { dst, func } => {
                    let f = self.make_closure(code!(), func);
                    { let v__ = Value::Object(f); put(&mut r!(dst), v__); }
                }
                Op::Class { dst, proto, func, parent } => {
                    let parent_v = if parent == NO_REG { None } else { Some(r!(parent).clone()) };
                    save!();
                    let (ctor, prototype) = tri!(self.make_class(code!(), func, parent_v));
                    { let v__ = Value::Object(ctor); put(&mut r!(dst), v__); }
                    { let v__ = Value::Object(prototype); put(&mut r!(proto), v__); }
                }
                Op::SetHome { func, home } => {
                    let h = r!(home).clone();
                    if let (Value::Object(f), Value::Object(h)) = (&r!(func), h)
                        && let Kind::Function(Func::Script(c)) = &mut f.borrow_mut().kind
                    {
                        c.set_home(Some(h));
                    }
                }
                Op::SetFields { class, func } => {
                    let fields = r!(func).clone();
                    if let (Value::Object(c), Value::Object(f)) = (&r!(class), fields)
                        && let Kind::Function(Func::Script(closure)) = &mut c.borrow_mut().kind
                    {
                        closure.set_fields(Some(f));
                    }
                }
                Op::SetFunctionName { func, name, prefix } => {
                    let (f, n) = (r!(func).clone(), r!(name).clone());
                    let text = match &n {
                        Value::Symbol(s) => match s.description() {
                            Some(d) => format!("[{d}]"),
                            None => String::new(),
                        },
                        Value::String(s) => String::from(s.as_str()),
                        other => {
                            save!();
                            String::from(tri!(self.to_string(other)).as_str())
                        }
                    };
                    let text = match prefix {
                        1 => format!("get {text}"),
                        2 => format!("set {text}"),
                        _ => text,
                    };
                    if let Value::Object(o) = &f {
                        o.borrow_mut().define_own(PropKey::Str(JsStr::new("name")), Value::string(text), shape::CONFIGURABLE);
                    }
                }
                Op::Regex { dst, idx } => {
                    let re = self.make_regexp(code!().regexes[idx as usize].clone());
                    { let v__ = Value::Object(re); put(&mut r!(dst), v__); }
                }
                Op::Template { dst, idx } => {
                    let t = self.template_object(code!(), idx);
                    { let v__ = Value::Object(t); put(&mut r!(dst), v__); }
                }

                Op::GetIter { dst, src, is_async } => {
                    let s = r!(src).clone();
                    save!();
                    let (a, b) = tri!(self.vm_get_iter(&s, is_async));
                    { let v__ = a; put(&mut r!(dst), v__); }
                    { let v__ = b; put(&mut r!(dst + 1), v__); }
                }
                Op::IterNext { dst, iter, done } => {
                    // Arrays and strings, unchanged: by index.
                    let fast = match (&r!(iter), &r!(iter + 1)) {
                        (Value::Object(o), Value::Number(n)) => {
                            let i = *n as usize;
                            match &o.borrow().kind {
                                Kind::Array(items) => Some(items.get(i).cloned()),
                                _ => Some(None),
                            }
                        }
                        (Value::String(s), Value::Number(n)) => {
                            let i = *n as usize;
                            Some(s.as_str()[i..].chars().next().map(|c| Value::String(JsStr::from_char(c))))
                        }
                        (_, Value::Undefined) => Some(None),
                        _ => None,
                    };
                    match fast {
                        Some(Some(v)) => {
                            let step = match &v {
                                Value::String(c) if matches!(r!(iter), Value::String(_)) => c.len8() as f64,
                                _ => 1.0,
                            };
                            if let Value::Number(n) = &mut r!(iter + 1) {
                                *n += step;
                            }
                            { let v__ = v; put(&mut r!(dst), v__); }
                        }
                        Some(None) => {
                            { let v__ = Value::Undefined; put(&mut r!(iter + 1), v__); }
                            pc = done as usize;
                        }
                        None => {
                            let (it, next) = (r!(iter).clone(), r!(iter + 1).clone());
                            save!();
                            match self.iterator_step(&it, &next) {
                                Ok(Some(v)) => { let v__ = v; put(&mut r!(dst), v__); }
                                Ok(None) => {
                                    { let v__ = Value::Undefined; put(&mut r!(iter + 1), v__); }
                                    pc = done as usize;
                                }
                                Err(e) => {
                                    { let v__ = Value::Undefined; put(&mut r!(iter + 1), v__); }
                                    throw!(e);
                                }
                            }
                        }
                    }
                }
                Op::IterClose { iter } => {
                    let next = r!(iter + 1).clone();
                    if next.is_object() {
                        let it = r!(iter).clone();
                        { let v__ = Value::Undefined; put(&mut r!(iter + 1), v__); }
                        save!();
                        tri!(self.iterator_close(&it));
                    } else {
                        { let v__ = Value::Undefined; put(&mut r!(iter + 1), v__); }
                    }
                }
                Op::IterCall { dst, iter } => {
                    let (it, next) = (r!(iter).clone(), r!(iter + 1).clone());
                    save!();
                    let v = match (&it, &next) {
                        (_, Value::Undefined) => self.iter_result(Value::Undefined, true),
                        (Value::Object(o), Value::Number(n)) => {
                            let item = match &o.borrow().kind {
                                Kind::Array(items) => items.get(*n as usize).cloned(),
                                _ => None,
                            };
                            match item {
                                Some(v) => {
                                    { let v__ = Value::Number(n + 1.0); put(&mut r!(iter + 1), v__); }
                                    self.iter_result(v, false)
                                }
                                None => {
                                    { let v__ = Value::Undefined; put(&mut r!(iter + 1), v__); }
                                    self.iter_result(Value::Undefined, true)
                                }
                            }
                        }
                        _ => tri!(self.call_function(&next, it, &[])),
                    };
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::IterResult { dst, src, done } => {
                    let result = r!(src).clone();
                    save!();
                    if !result.is_object() {
                        let what = self.display(&result);
                        throw!(self.error("TypeError", format!("Iterator result {what} is not an object")));
                    }
                    let d = tri!(self.get(&result, "done"));
                    if truthy(&d) {
                        pc = done as usize;
                    } else {
                        let v = tri!(self.get(&result, "value"));
                        { let v__ = v; put(&mut r!(dst), v__); }
                    }
                }
                Op::ForIn { dst, obj } => {
                    let o = r!(obj).clone();
                    save!();
                    let it = tri!(self.for_in_iterator(&o));
                    { let v__ = it; put(&mut r!(dst), v__); }
                }
                Op::ForInNext { dst, iter, done } => {
                    let it = r!(iter).clone();
                    save!();
                    match tri!(self.for_in_next(&it)) {
                        Some(k) => { let v__ = k; put(&mut r!(dst), v__); }
                        None => pc = done as usize,
                    }
                }

                Op::GeneratorStart => {
                    save!();
                    return Flow::Exit(Exit::Start);
                }
                Op::Yield { src, .. } => {
                    let v = r!(src).clone();
                    save!();
                    return Flow::Exit(Exit::Yield(v));
                }
                Op::YieldStar { dst, iter, sent } => {
                    // An array or string read by index: switch to its real
                    // iterator (yield* needs next/throw/return).
                    if let Value::Number(_) = r!(iter + 1) {
                        let v = r!(iter).clone();
                        save!();
                        let (i, n) = tri!(self.get_iterator(&v));
                        { let v__ = i; put(&mut r!(iter), v__); }
                        { let v__ = n; put(&mut r!(iter + 1), v__); }
                    }
                    let (it, next, s) = (r!(iter).clone(), r!(iter + 1).clone(), r!(sent).clone());
                    let mode = core::mem::replace(&mut self.resume_mode, Resume::Next);
                    save!();
                    let is_async = code!().is(ASYNC);
                    if is_async {
                        // Async: the inner iterator's next/throw/return
                        // gives a promise, awaited (coming back here with
                        // its result in `sent`) before it's looked at.
                        // iter + 2 holds the mode while it's awaited.
                        let waiting = core::mem::replace(&mut r!(iter + 2), Value::Undefined);
                        let step = if let Value::Number(m) = waiting {
                            if mode == Resume::Throw {
                                // The promise was rejected.
                                throw!(s);
                            }
                            let was_return = m == 2.0;
                            match tri!(self.yield_result(s)) {
                                YieldStep::Done(v) if was_return => YieldStep::Return(v),
                                other => other,
                            }
                        } else {
                            match tri!(self.yield_star_call(&it, &next, s, mode)) {
                                Ok(promise) => {
                                    r!(iter + 2) = Value::Number(match mode {
                                        Resume::Next => 0.0,
                                        Resume::Throw => 1.0,
                                        Resume::Return => 2.0,
                                    });
                                    self.frames.last_mut().unwrap().pc = pc - 1;
                                    return Flow::Exit(Exit::Await(promise));
                                }
                                Err(step) => step,
                            }
                        };
                        match step {
                            YieldStep::Done(v) => { let v__ = v; put(&mut r!(dst), v__); }
                            YieldStep::Yield(v) => {
                                self.frames.last_mut().unwrap().pc = pc - 1;
                                return Flow::Exit(Exit::Yield(v));
                            }
                            YieldStep::Return(v) => {
                                self.set_return_value(v);
                                throw!(Value::Symbol(self.intrinsics.return_signal.clone()));
                            }
                        }
                        return finish!();
                    }
                    match tri!(self.yield_star_step(&it, &next, s, mode, is_async)) {
                        YieldStep::Done(v) => { let v__ = v; put(&mut r!(dst), v__); }
                        YieldStep::Yield(v) => {
                            // Back to this instruction when resumed.
                            self.frames.last_mut().unwrap().pc = pc - 1;
                            return Flow::Exit(Exit::Yield(v));
                        }
                        YieldStep::Return(v) => {
                            // The inner iterator finished a `return()`:
                            // this generator returns too.
                            self.set_return_value(v);
                            throw!(Value::Symbol(self.intrinsics.return_signal.clone()));
                        }
                    }
                }
                Op::Await { src, .. } => {
                    let v = r!(src).clone();
                    save!();
                    return Flow::Exit(Exit::Await(v));
                }

                Op::TryStart { handler, exc, finally } => {
                    let f = self.frames.last_mut().unwrap();
                    let env = f.env.clone();
                    f.handlers.push(Handler { pc: handler, exc, finally, env });
                }
                Op::TryEnd => {
                    self.frames.last_mut().unwrap().handlers.pop();
                }
                Op::JumpIfHas { obj, ic, to } => {
                    let o = r!(obj).clone();
                    let key = code!().ics[ic as usize].key.clone();
                    save!();
                    if let Value::Object(o) = &o {
                        let has = tri!(self.has_key(o, &key));
                        if has && !tri!(self.unscopable(o, &key)) {
                            pc = to as usize;
                        }
                    }
                }

                Op::ImportMeta { dst } => {
                    let v = crate::module::import_meta(self, code!());
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::DynamicImport { dst, src } => {
                    let s = r!(src).clone();
                    save!();
                    let v = crate::module::dynamic_import(self, code!(), &s);
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::GetImport { dst, idx } => {
                    let v = crate::module::read_import(code!(), idx);
                    match v {
                        Ok(v) => { let v__ = v; put(&mut r!(dst), v__); }
                        Err(name) => throw!(self.error("ReferenceError", format!("{name} is not defined"))),
                    }
                }
                Op::GetNamespace { dst, idx } => {
                    let v = crate::module::read_namespace(self, code!(), idx);
                    { let v__ = v; put(&mut r!(dst), v__); }
                }
                Op::Debugger | Op::Nop => {}
            }
        }
        finish!()
    }

    /// The running frame's `this`: for sloppy functions, undefined and
    /// null become the global object and primitives objects (once, kept).
    fn frame_this(&mut self) -> Option<Value> {
        let f = self.frames.last().unwrap();
        let t = f.this.as_ref()?;
        if f.code.flags & (STRICT | ARROW) != 0 || matches!(t, Value::Object(_)) {
            return Some(t.clone());
        }
        let converted = match t {
            Value::Undefined | Value::Null => Value::Object(self.global.clone()),
            other => Value::Object(self.box_primitive(other.clone())),
        };
        self.frames.last_mut().unwrap().this = Some(converted.clone());
        Some(converted)
    }

    /// Calls with the arguments in registers: a native function gets them
    /// copied to a small buffer on the program's stack, not the heap.
    fn call_from_regs(&mut self, callee: &Value, this: Value, at: usize, argc: usize) -> Thrown<Value> {
        if argc <= 6 {
            let mut buffer: [Value; 6] = [const { Value::Undefined }; 6];
            for (i, slot) in buffer.iter_mut().enumerate().take(argc) {
                *slot = self.stack[at + i].clone();
            }
            return self.call_function(callee, this, &buffer[..argc]);
        }
        let list: Vec<Value> = self.stack[at..at + argc].to_vec();
        self.call_function(callee, this, &list)
    }

    /// As `try_push_script`, with the arguments already on the stack.
    fn push_script_from(&mut self, f: &Value, this: Value, at: usize, argc: usize, dst: Reg) -> Option<Thrown<()>> {
        let Value::Object(fo) = f else { return None };
        let (code, env, this, nt, home) = {
            let b = fo.borrow();
            match &b.kind {
                Kind::Function(Func::Script(c)) if c.code.flags & (CLASS_CONSTRUCTOR | GENERATOR | ASYNC) == 0 => {
                    let this = if c.code.is(ARROW) { c.this.clone().unwrap_or(Value::Undefined) } else { this };
                    let nt = if c.code.is(ARROW) { c.new_target().unwrap_or(Value::Undefined) } else { Value::Undefined };
                    (c.code.clone(), c.env.clone(), this, nt, c.home())
                }
                _ => return None,
            }
        };
        let restore = self.stack.len();
        Some(self.push_frame(code, env, Some(fo.clone()), Some(this), nt, home, at, argc, dst, 0, restore))
    }

    /// Calls a script's plain function by pushing its frame (no
    /// recursion), if `f` is one; the result goes to `dst`.
    fn try_push_script(&mut self, f: &Value, this: Value, args: &[Value], dst: Reg) -> Option<Thrown<()>> {
        let Value::Object(fo) = f else { return None };
        let (code, env, this, nt, home) = {
            let b = fo.borrow();
            match &b.kind {
                Kind::Function(Func::Script(c)) if c.code.flags & (CLASS_CONSTRUCTOR | GENERATOR | ASYNC) == 0 => {
                    let this = if c.code.is(ARROW) { c.this.clone().unwrap_or(Value::Undefined) } else { this };
                    let nt = if c.code.is(ARROW) { c.new_target().unwrap_or(Value::Undefined) } else { Value::Undefined };
                    (c.code.clone(), c.env.clone(), this, nt, c.home())
                }
                _ => return None,
            }
        };
        let restore = self.stack.len();
        self.stack.extend_from_slice(args);
        Some(self.push_frame(code, env, Some(fo.clone()), Some(this), nt, home, restore, args.len(), dst, 0, restore))
    }

    pub(crate) fn list_from_array_like(&mut self, v: &Value) -> Thrown<Vec<Value>> {
        if let Value::Object(o) = v {
            match &o.borrow().kind {
                Kind::Array(items) | Kind::Arguments(items) => return Ok(items.clone()),
                _ => {}
            }
        } else {
            return self.type_error("CreateListFromArrayLike called on non-object");
        }
        let n = self.length_of(v)?;
        let mut out = Vec::with_capacity(n.min(1 << 20));
        for i in 0..n {
            out.push(self.get_key(v, &PropKey::Index(i as u32))?);
        }
        Ok(out)
    }

    /// What a failed call names: "o.method", "f", or the value.
    fn callee_text(&mut self, code: &FunctionCode, call_pc: usize, callee: &Value) -> String {
        // Look back for the instruction that loaded the callee.
        let target = match code.ops[call_pc] {
            Op::Call { func, .. } | Op::CallSpread { func, .. } | Op::New { func, .. } | Op::NewSpread { func, .. } => func,
            _ => return self.display(callee),
        };
        for at in (0..call_pc).rev().take(64) {
            match code.ops[at] {
                Op::GetProp { dst, obj, ic } if dst == target => {
                    let key = code.ics[ic as usize].key.display();
                    let base = (0..at).rev().take(16).find_map(|j| match code.ops[j] {
                        Op::GetGlobal { dst, ic } | Op::TypeofGlobal { dst, ic } if dst == obj => Some(code.ics[ic as usize].key.display()),
                        Op::GetProp { dst, ic, .. } if dst == obj => Some(code.ics[ic as usize].key.display()),
                        Op::This { dst } if dst == obj => Some(String::from("this")),
                        Op::GetLex { dst, slot } if dst == obj => self.lex_name(slot),
                        _ => None,
                    });
                    return match base {
                        Some(b) => format!("{b}.{key}"),
                        None => format!("{}.{key}", self.local_name(code, obj).unwrap_or_else(|| String::from("(intermediate value)"))),
                    };
                }
                Op::GetGlobal { dst, ic } | Op::TypeofGlobal { dst, ic } if dst == target => return code.ics[ic as usize].key.display(),
                Op::GetLex { dst, slot } if dst == target => {
                    if let Some(n) = self.lex_name(slot) {
                        return n;
                    }
                }
                Op::Call { dst, .. } | Op::GetElem { dst, .. } | Op::Mov { dst, .. } | Op::GetEnv { dst, .. } if dst == target => break,
                _ => {}
            }
        }
        self.display(callee)
    }

    /// The name of the top-level let or const in `slot`.
    fn lex_name(&self, slot: u32) -> Option<String> {
        let lex = self.global_lex.borrow();
        match &lex.props {
            Props::Shaped { shape, values } if (slot as usize) < values.len() => Some(shape.entry(slot as usize).key.display()),
            _ => None,
        }
    }

    fn local_name(&self, _code: &FunctionCode, _reg: Reg) -> Option<String> {
        None
    }

    pub(crate) fn type_name(&self, t: &'static str) -> JsStr {
        JsStr::new(t)
    }

    fn make_arguments(&mut self) -> Value {
        let (args, callee, strict) = {
            let f = self.frames.last().unwrap();
            (f.args.clone(), f.callee.clone(), f.code.is(STRICT))
        };
        let n = args.len();
        let o = Obj::new(Some(self.protos.object.clone()), Kind::Arguments(args));
        {
            let mut b = o.borrow_mut();
            b.define_own(PropKey::Str(JsStr::new("length")), Value::Number(n as f64), shape::HIDDEN);
            b.define_own(PropKey::Sym(self.sym.iterator.clone()), Value::Object(self.intrinsics.array_values.clone()), shape::HIDDEN);
        }
        if strict {
            let thrower = Value::Object(self.intrinsics.throw_type_error.clone());
            self.define_accessor_key(&o, PropKey::Str(JsStr::new("callee")), Some(thrower.clone()), Some(thrower), false);
        } else if let Some(c) = callee {
            o.borrow_mut().define_own(PropKey::Str(JsStr::new("callee")), Value::Object(c), shape::HIDDEN);
        }
        Value::Object(o)
    }

    fn make_closure(&mut self, code: &FunctionCode, func: u32) -> Obj {
        let inner = code.funcs[func as usize].clone();
        let arrow_this = if inner.is(ARROW) { self.frame_this() } else { None };
        let f = self.frames.last().unwrap();
        let env = f.env.clone();
        let (this, new_target, home) = if inner.is(ARROW) { (Some(arrow_this.unwrap_or(Value::Undefined)), Some(f.new_target.clone()), f.home.clone()) } else { (None, None, None) };
        let proto = if inner.is(GENERATOR) {
            if inner.is(ASYNC) { self.protos.async_generator_function.clone() } else { self.protos.generator_function.clone() }
        } else if inner.is(ASYNC) {
            self.protos.async_function.clone()
        } else {
            self.protos.function.clone()
        };
        let name = inner.name.clone();
        let length = inner.length as usize;
        let mut closure = Closure::new(inner, env);
        closure.this = this;
        closure.set_new_target(new_target);
        closure.set_home(home);
        let kind = Kind::Function(Func::Script(closure));
        // Functions all start with `length` and `name`: their shape is made
        // once (for each prototype a function may have).
        let shape = self.function_shape(&proto);
        let o = Obj(Rc::new(core::cell::RefCell::new(Object::with_props(Some(proto), kind, Props::Shaped { shape, values: Slots::two(Value::Number(length as f64), Value::String(name)) }))));
        self.gc_track(&o);
        o
    }

    /// The shape of a fresh function with prototype `proto` (`length`,
    /// then `name`).
    fn function_shape(&mut self, proto: &Obj) -> Rc<crate::shape::Shape> {
        if let Some((p, s)) = self.names.function_shapes.iter().find(|(p, _)| p.same(proto)) {
            let _ = p;
            return s.clone();
        }
        let probe = Obj::new(Some(proto.clone()), Kind::Plain);
        Interp::name_function(&probe, JsStr::empty(), 0);
        let shape = match &probe.borrow().props {
            Props::Shaped { shape, .. } => shape.clone(),
            Props::Dict(_) => crate::shape::Shape::root(),
        };
        self.names.function_shapes.push((proto.clone(), shape.clone()));
        shape
    }

    fn make_class(&mut self, code: &FunctionCode, func: u32, parent: Option<Value>) -> Thrown<(Obj, Obj)> {
        let (proto_parent, ctor_parent) = match parent {
            None => (Some(self.protos.object.clone()), self.protos.function.clone()),
            Some(Value::Null) => (None, self.protos.function.clone()),
            Some(p) => {
                if !self.is_constructor(&p) {
                    let what = self.display(&p);
                    return self.type_error(format!("Class extends value {what} is not a constructor or null"));
                }
                let pp = self.get(&p, "prototype")?;
                let proto_parent = match pp {
                    Value::Object(o) => Some(o),
                    Value::Null => None,
                    _ => return self.type_error("Class extends value does not have valid prototype property"),
                };
                (proto_parent, p.as_object().unwrap().clone())
            }
        };
        let prototype = Obj::new(proto_parent, Kind::Plain);
        let inner = code.funcs[func as usize].clone();
        let env = self.frames.last().unwrap().env.clone();
        let name = inner.name.clone();
        let length = inner.length as usize;
        let mut closure = Closure::new(inner, env);
        closure.set_home(Some(prototype.clone()));
        let ctor = Obj::new(Some(ctor_parent), Kind::Function(Func::Script(closure)));
        {
            let mut b = ctor.borrow_mut();
            b.flags |= IS_CLASS | IS_CONSTRUCTOR;
            b.define_own(PropKey::Str(JsStr::new("length")), Value::Number(length as f64), shape::CONFIGURABLE);
            b.define_own(PropKey::Str(JsStr::new("name")), Value::String(name), shape::CONFIGURABLE);
            b.define_own(PropKey::Str(JsStr::new("prototype")), Value::Object(prototype.clone()), 0);
        }
        prototype.define_key(PropKey::Str(JsStr::new("constructor")), Value::Object(ctor.clone()), shape::HIDDEN);
        self.gc_track(&ctor);
        self.gc_track(&prototype);
        Ok((ctor, prototype))
    }

    fn super_call(&mut self, args: &[Value]) -> Thrown<Value> {
        let (callee, new_target, has_this) = {
            let f = self.frames.last().unwrap();
            (f.callee.clone(), f.new_target.clone(), f.this.is_some())
        };
        // In an arrow function, `super()` is the enclosing constructor's:
        // not supported beyond the class's own constructor.
        let Some(callee) = callee else { return self.throw("SyntaxError", "'super' keyword unexpected here") };
        if has_this {
            return self.throw("ReferenceError", "Super constructor may only be called once");
        }
        let parent = callee.borrow().proto.clone();
        let parent = parent.map_or(Value::Null, Value::Object);
        if !self.is_constructor(&parent) {
            return self.type_error("Super constructor is not a constructor");
        }
        let this = self.construct_with(&parent, args, &new_target)?;
        self.frames.last_mut().unwrap().this = Some(this.clone());
        let fields = match &callee.borrow().kind {
            Kind::Function(Func::Script(c)) => c.fields(),
            _ => None,
        };
        if let Some(fields) = fields {
            self.call_function(&Value::Object(fields), this.clone(), &[])?;
        }
        Ok(this)
    }

    fn template_object(&mut self, code: &FunctionCode, idx: u32) -> Obj {
        let (cooked, raw, cache) = &code.templates[idx as usize];
        if let Some(t) = cache.borrow().as_ref() {
            return t.clone();
        }
        let raw_arr = self.array_obj(raw.iter().map(|s| Value::String(s.clone())).collect());
        raw_arr.borrow_mut().flags = FROZEN | SEALED;
        let arr = self.array_obj(cooked.iter().map(|s| s.clone().map_or(Value::Undefined, Value::String)).collect());
        arr.borrow_mut().define_own(PropKey::Str(JsStr::new("raw")), Value::Object(raw_arr), 0);
        arr.borrow_mut().flags = FROZEN | SEALED;
        *cache.borrow_mut() = Some(arr.clone());
        arr
    }

    // Globals.

    fn get_global(&mut self, code: &FunctionCode, ic: u32, typeof_: bool) -> Thrown<Value> {
        let entry = &code.ics[ic as usize];
        let c = entry.cache.get();
        let lex_shape = self.global_lex.borrow().props.shape_id();
        if c.kind == CACHE_LEX && c.lex_shape == lex_shape {
            return Ok(self.global_lex.borrow().props.value(c.slot as usize).clone());
        }
        if c.kind == CACHE_OWN && c.lex_shape == lex_shape {
            let g = self.global.borrow();
            if g.props.shape_id() == c.shape {
                return Ok(g.props.value(c.slot as usize).clone());
            }
        }
        let key = entry.key.clone();
        if let Some((slot, _)) = self.global_lex.borrow().props.find(&key) {
            entry.cache.set(Cache { kind: CACHE_LEX, slot: slot as u32, lex_shape, ..Default::default() });
            return Ok(self.global_lex.borrow().props.value(slot).clone());
        }
        let own = {
            let g = self.global.borrow();
            g.props.find(&key).filter(|(_, f)| f & shape::ACCESSOR == 0).map(|(slot, _)| (slot, g.props.shape_id(), g.props.value(slot).clone()))
        };
        if let Some((slot, shape_id, v)) = own {
            if shape_id != 0 {
                entry.cache.set(Cache { kind: CACHE_OWN, slot: slot as u32, shape: shape_id, lex_shape, ..Default::default() });
            }
            return Ok(v);
        }
        let global = self.global.clone();
        if self.has_key(&global, &key)? {
            return self.get_with(&global, &key, &Value::Object(global.clone()));
        }
        if typeof_ {
            return Ok(Value::Undefined);
        }
        self.throw("ReferenceError", format!("{} is not defined", key.display()))
    }

    fn set_global(&mut self, code: &FunctionCode, ic: u32, value: Value) -> Thrown<()> {
        let entry = &code.ics[ic as usize];
        let key = entry.key.clone();
        let lex = self.global_lex.borrow().props.find(&key);
        if let Some((slot, flags)) = lex {
            if flags & shape::WRITABLE == 0 {
                return self.type_error("Assignment to constant variable.");
            }
            let lex_shape = self.global_lex.borrow().props.shape_id();
            entry.cache.set(Cache { kind: CACHE_LEX, slot: slot as u32, lex_shape, ..Default::default() });
            *self.global_lex.borrow_mut().props.value_mut(slot) = value;
            return Ok(());
        }
        let own = self.global.borrow().props.find(&key);
        if let Some((slot, flags)) = own
            && flags & (shape::ACCESSOR | shape::WRITABLE) == shape::WRITABLE
        {
            *self.global.borrow_mut().props.value_mut(slot) = value;
            return Ok(());
        }
        let global = self.global.clone();
        if !self.has_key(&global, &key)? && code.is(STRICT) {
            return self.throw("ReferenceError", format!("{} is not defined", key.display()));
        }
        self.set_key(&Value::Object(global), key, value, code.is(STRICT))?;
        Ok(())
    }

    // Properties, the slow way (filling caches).

    fn get_prop_slow(&mut self, code: &FunctionCode, ic: u32, target: &Value) -> Thrown<Value> {
        let entry = &code.ics[ic as usize];
        let key = entry.key.clone();
        let epoch = PROTO_EPOCH.load(core::sync::atomic::Ordering::Relaxed);
        // Where it is, for the cache: own (or on a prototype), data only.
        let start = match target {
            Value::Object(o) => Some((o.clone(), o.borrow().props.shape_id())),
            Value::String(_) => Some((self.protos.string.clone(), STRING_SHAPE)),
            _ => None,
        };
        if let Some((start, receiver_shape)) = start
            && receiver_shape != 0
        {
            let own_receiver = matches!(target, Value::Object(_));
            let mut holder = start;
            let mut depth = 0;
            loop {
                let found = {
                    let b = holder.borrow();
                    if !is_plain_for_cache(&b.kind, &key) || b.props.is_dict() {
                        None
                    } else {
                        Some(b.props.find(&key))
                    }
                };
                match found {
                    None => break,
                    Some(Some((slot, flags))) => {
                        if flags & shape::ACCESSOR == 0 {
                            let v = holder.borrow().props.value(slot).clone();
                            if depth == 0 && own_receiver {
                                entry.cache.set(Cache { shape: receiver_shape, slot: slot as u32, kind: CACHE_OWN, ..Default::default() });
                            } else {
                                entry.cache.set(Cache { shape: receiver_shape, slot: slot as u32, kind: CACHE_PROTO, epoch, ..Default::default() });
                                *entry.holder.borrow_mut() = Some(holder.clone());
                            }
                            return Ok(v);
                        }
                        break;
                    }
                    Some(None) => {
                        let next = holder.borrow().proto.clone();
                        match next {
                            Some(p) => {
                                holder = p;
                                depth += 1;
                            }
                            None => break,
                        }
                    }
                }
            }
        }
        self.get_key(target, &key)
    }

    fn set_prop_slow(&mut self, code: &FunctionCode, ic: u32, target: &Value, value: Value) -> Thrown<()> {
        let entry = &code.ics[ic as usize];
        let key = entry.key.clone();
        let strict = code.is(STRICT);
        let epoch = PROTO_EPOCH.load(core::sync::atomic::Ordering::Relaxed);
        let before = match target {
            Value::Object(o) => {
                let b = o.borrow();
                let plain = is_plain_for_cache(&b.kind, &key) && b.flags & IS_PROTO == 0;
                if plain { b.props.shape_id() } else { 0 }
            }
            _ => 0,
        };
        self.set_key(target, key.clone(), value, strict)?;
        if before == 0 {
            return Ok(());
        }
        let Value::Object(o) = target else { return Ok(()) };
        let b = o.borrow();
        let Props::Shaped { shape, values } = &b.props else { return Ok(()) };
        if let Some((slot, flags)) = shape.find(&key)
            && flags & (shape::ACCESSOR | shape::WRITABLE) == shape::WRITABLE
        {
            if shape.id == before {
                entry.cache.set(Cache { shape: before, slot: slot as u32, kind: CACHE_OWN, ..Default::default() });
            } else if slot + 1 == values.len() && flags == shape::DEFAULT {
                entry.cache.set(Cache { shape: before, slot: slot as u32, kind: CACHE_ADD, epoch, ..Default::default() });
                *entry.next.borrow_mut() = Some(shape.clone());
            }
        }
        Ok(())
    }

    fn delete_value(&mut self, target: &Value, key: &PropKey, strict: bool) -> Thrown<bool> {
        let o = match target {
            Value::Object(o) => o.clone(),
            Value::Undefined | Value::Null => return self.type_error(format!("Cannot convert undefined or null to object")),
            other => self.box_primitive(other.clone()),
        };
        let ok = self.delete_key(&o, key)?;
        if !ok && strict {
            let what = self.display(target);
            return self.type_error(format!("Cannot delete property '{}' of {what}", key.display()));
        }
        Ok(ok)
    }

    /// Copies own enumerable properties of `from` to `to` (`{...from}`),
    /// leaving out `excluded`.
    pub fn copy_data_properties(&mut self, to: &Obj, from: &Value, excluded: &[PropKey]) -> Thrown<()> {
        let source = match from {
            Value::Undefined | Value::Null => return Ok(()),
            Value::Object(o) => o.clone(),
            Value::String(_) => self.to_object(from)?,
            _ => return Ok(()),
        };
        // Plain objects quickly.
        let quick = {
            let b = source.borrow();
            matches!(b.kind, Kind::Plain | Kind::Error | Kind::Function(_)) && b.flags & FROZEN == 0
        };
        if quick {
            let mut list: Vec<(PropKey, Value, bool)> = Vec::new();
            source.borrow().props.each(|k, f, v| {
                if f & shape::ENUMERABLE != 0 && !k.is_private() && !excluded.contains(k) {
                    list.push((k.clone(), v.clone(), f & shape::ACCESSOR != 0));
                }
            });
            for (k, v, accessor) in list {
                let v = if accessor {
                    match accessor_pair(&v).0 {
                        Some(g) => self.call_function(&g, Value::Object(source.clone()), &[])?,
                        None => Value::Undefined,
                    }
                } else {
                    v
                };
                self.create_data_property(to, k, v)?;
            }
            return Ok(());
        }
        let keys = self.own_keys(&source)?;
        for k in keys {
            if excluded.contains(&k) {
                continue;
            }
            if let Some(d) = self.get_own_property(&source, &k)?
                && d.enumerable == Some(true)
            {
                let v = self.get_with(&source, &k, &Value::Object(source.clone()))?;
                self.create_data_property(to, k, v)?;
            }
        }
        Ok(())
    }

    fn private_get(&mut self, target: &Value, name: &Value) -> Thrown<Value> {
        let (Value::Object(o), Value::Symbol(s)) = (target, name) else {
            return self.type_error("Cannot read private member from an object whose class did not declare it");
        };
        let key = PropKey::Sym(s.clone());
        let found = o.borrow().props.find(&key).map(|(slot, flags)| (o.borrow().props.value(slot).clone(), flags));
        match found {
            Some((v, flags)) if flags & shape::ACCESSOR != 0 => match accessor_pair(&v).0 {
                Some(g) => self.call_function(&g, target.clone(), &[]),
                None => self.type_error(format!("'{}' was defined without a getter", s.description().map(|d| d.as_str()).unwrap_or(""))),
            },
            Some((v, _)) => Ok(v),
            None => self.type_error(format!("Cannot read private member {} from an object whose class did not declare it", s.description().map(|d| d.as_str()).unwrap_or(""))),
        }
    }

    fn private_set(&mut self, target: &Value, name: &Value, value: Value) -> Thrown<()> {
        let (Value::Object(o), Value::Symbol(s)) = (target, name) else {
            return self.type_error("Cannot write private member to an object whose class did not declare it");
        };
        let key = PropKey::Sym(s.clone());
        let found = o.borrow().props.find(&key);
        match found {
            Some((slot, flags)) if flags & shape::ACCESSOR != 0 => {
                let pair = o.borrow().props.value(slot).clone();
                match accessor_pair(&pair).1 {
                    Some(setter) => {
                        self.call_function(&setter, target.clone(), &[value])?;
                        Ok(())
                    }
                    None => self.type_error(format!("'{}' was defined without a setter", s.description().map(|d| d.as_str()).unwrap_or(""))),
                }
            }
            Some((_, flags)) if flags & shape::WRITABLE == 0 => self.type_error(format!("Private method '{}' is not writable", s.description().map(|d| d.as_str()).unwrap_or(""))),
            Some((slot, _)) => {
                *o.borrow_mut().props.value_mut(slot) = value;
                Ok(())
            }
            None => self.type_error(format!("Cannot write private member {} to an object whose class did not declare it", s.description().map(|d| d.as_str()).unwrap_or(""))),
        }
    }

    fn define_private_method(&mut self, target: &Value, name: &Value, f: Value, kind: u8) -> Thrown<()> {
        let (Value::Object(o), Value::Symbol(s)) = (target, name) else { return Ok(()) };
        let key = PropKey::Sym(s.clone());
        match kind {
            0 => o.borrow_mut().define_own(key, f, 0),
            1 => self.define_accessor_key(o, key, Some(f), None, false),
            2 => self.define_accessor_key(o, key, None, Some(f), false),
            _ => {
                // Install on the instance what the class put on its
                // prototype (the fields function's home).
                let home = self.frames.last().unwrap().home.clone();
                let Some(home) = home else { return Ok(()) };
                let found = home.borrow().props.find(&key).map(|(slot, flags)| (home.borrow().props.value(slot).clone(), flags));
                if let Some((v, flags)) = found {
                    if o.borrow().props.find(&key).is_some() && kind == 3 {
                        return self.type_error("Cannot initialize private methods twice on the same object");
                    }
                    if flags & shape::ACCESSOR != 0 {
                        let (g, st) = accessor_pair(&v);
                        if o.borrow().props.find(&key).is_none() {
                            self.define_accessor_key(o, key, g, st, false);
                        }
                    } else {
                        o.borrow_mut().define_own(key, v, 0);
                    }
                }
            }
        }
        Ok(())
    }

    fn unscopable(&mut self, o: &Obj, key: &PropKey) -> Thrown<bool> {
        let u = self.get_with(o, &PropKey::Sym(self.sym.unscopables.clone()), &Value::Object(o.clone()))?;
        if let Value::Object(_) = u {
            let v = self.get_key(&u, key)?;
            return Ok(truthy(&v));
        }
        Ok(false)
    }

    // Operators.

    /// `a + b` (anything but two numbers or two strings).
    pub fn add(&mut self, a: &Value, b: &Value) -> Thrown<Value> {
        let pa = self.to_primitive(a, false)?;
        let pb = self.to_primitive(b, false)?;
        if matches!(pa, Value::String(_)) || matches!(pb, Value::String(_)) {
            let sa = self.to_string(&pa)?;
            let sb = self.to_string(&pb)?;
            return Ok(Value::String(JsStr::concat(&sa, &sb)));
        }
        let na = self.to_numeric(&pa)?;
        let nb = self.to_numeric(&pb)?;
        match (na, nb) {
            (Value::Number(x), Value::Number(y)) => Ok(Value::Number(x + y)),
            (Value::BigInt(x), Value::BigInt(y)) => Ok(Value::BigInt(Rc::new(x.add(&y)))),
            _ => self.type_error("Cannot mix BigInt and other types, use explicit conversions"),
        }
    }

    /// An arithmetic operator on anything (numbers or BigInts).
    pub(crate) fn arith_slow(&mut self, a: &Value, b: &Value, op: &str) -> Thrown<Value> {
        let na = self.to_numeric(a)?;
        let nb = self.to_numeric(b)?;
        match (&na, &nb) {
            (Value::Number(x), Value::Number(y)) => {
                let (x, y) = (*x, *y);
                Ok(Value::Number(match op {
                    "-" => x - y,
                    "*" => x * y,
                    "/" => x / y,
                    "%" => crate::number::modulo(x, y),
                    "**" => crate::number::pow(x, y),
                    "&" => (crate::number::to_int32(x) & crate::number::to_int32(y)) as f64,
                    "|" => (crate::number::to_int32(x) | crate::number::to_int32(y)) as f64,
                    "^" => (crate::number::to_int32(x) ^ crate::number::to_int32(y)) as f64,
                    "<<" => crate::number::to_int32(x).wrapping_shl(crate::number::to_uint32(y) & 31) as f64,
                    ">>" => (crate::number::to_int32(x) >> (crate::number::to_uint32(y) & 31)) as f64,
                    ">>>" => (crate::number::to_uint32(x) >> (crate::number::to_uint32(y) & 31)) as f64,
                    _ => f64::NAN,
                }))
            }
            (Value::BigInt(x), Value::BigInt(y)) => crate::builtins::bigint::binary(self, x, y, op),
            _ => self.type_error("Cannot mix BigInt and other types, use explicit conversions"),
        }
    }

    /// `<`, `<=`, `>`, `>=` on anything.
    pub fn compare(&mut self, a: &Value, b: &Value, cmp: Cmp) -> Thrown<bool> {
        // Operands are converted left to right; > and <= swap them.
        let pa = self.to_primitive_hint(a, "number")?;
        let pb = self.to_primitive_hint(b, "number")?;
        let (x, y, swap) = match cmp {
            Cmp::Lt | Cmp::Ge => (pa, pb, false),
            Cmp::Gt | Cmp::Le => (pb, pa, true),
        };
        let _ = swap;
        let less = self.less_than(&x, &y)?;
        Ok(match cmp {
            Cmp::Lt | Cmp::Gt => less == Some(true),
            Cmp::Ge | Cmp::Le => less == Some(false),
        })
    }

    /// x < y, or None if undefined (NaN).
    fn less_than(&mut self, x: &Value, y: &Value) -> Thrown<Option<bool>> {
        if let (Value::String(a), Value::String(b)) = (x, y) {
            return Ok(Some(a.cmp16(b) == core::cmp::Ordering::Less));
        }
        match (x, y) {
            (Value::BigInt(a), Value::String(s)) => return Ok(crate::bigint::BigInt::parse(s).map(|b| a.cmp(&b) == core::cmp::Ordering::Less)),
            (Value::String(s), Value::BigInt(b)) => return Ok(crate::bigint::BigInt::parse(s).map(|a| a.cmp(b) == core::cmp::Ordering::Less)),
            _ => {}
        }
        let nx = self.to_numeric(x)?;
        let ny = self.to_numeric(y)?;
        Ok(match (&nx, &ny) {
            (Value::Number(a), Value::Number(b)) => {
                if a.is_nan() || b.is_nan() {
                    None
                } else {
                    Some(a < b)
                }
            }
            (Value::BigInt(a), Value::BigInt(b)) => Some(a.cmp(b) == core::cmp::Ordering::Less),
            (Value::BigInt(a), Value::Number(n)) => a.cmp_f64(*n).map(|o| o == core::cmp::Ordering::Less),
            (Value::Number(n), Value::BigInt(b)) => b.cmp_f64(*n).map(|o| o == core::cmp::Ordering::Greater),
            _ => None,
        })
    }

    // Iteration.

    /// An iterator for for-of: an array or string unchanged, by index
    /// (the iterated value and a number), else the iterator and `next`.
    fn vm_get_iter(&mut self, v: &Value, is_async: bool) -> Thrown<(Value, Value)> {
        if is_async {
            let method = self.get_key(v, &PropKey::Sym(self.sym.async_iterator.clone()))?;
            if !method.is_nullish() {
                let it = self.call_function(&method, v.clone(), &[])?;
                if !it.is_object() {
                    return self.type_error("Result of the Symbol.asyncIterator method is not an object");
                }
                let next = self.get(&it, "next")?;
                return Ok((it, next));
            }
            // A sync iterator, its values awaited (AsyncFromSyncIterator).
            let (it, next) = self.get_iterator(v)?;
            return Ok(self.async_from_sync(it, next));
        }
        match v {
            Value::Object(o) if matches!(o.borrow().kind, Kind::Array(_)) && self.array_iteration_untouched(o) => return Ok((v.clone(), Value::Number(0.0))),
            Value::String(_) if !is_async && self.string_iteration_untouched() => return Ok((v.clone(), Value::Number(0.0))),
            _ => {}
        }
        self.get_iterator(v)
    }

    /// An async iterator reading a sync one, awaiting its values.
    pub(crate) fn async_from_sync(&mut self, it: Value, next: Value) -> (Value, Value) {
        let wrapper = Obj::new(Some(self.protos.async_from_sync_iterator.clone()), Kind::Plain);
        let step: Captured = |i, d, _, a| {
            let args: Vec<Value> = a.first().cloned().into_iter().collect();
            let result = i.call_function(&d[1], d[0].clone(), &args);
            Ok(async_from_sync_result(i, result))
        };
        let throw: Captured = |i, d, _, a| {
            let thrown = a.first().cloned().unwrap_or(Value::Undefined);
            let result = match i.get(&d[0], "throw") {
                Ok(t) if t.is_nullish() => {
                    // No throw(): close the iterator, and reject.
                    let closed = match i.get(&d[0], "return") {
                        Ok(r) if !r.is_nullish() => i.call_function(&r, d[0].clone(), &[]).map(|_| ()),
                        Ok(_) => Ok(()),
                        Err(e) => Err(e),
                    };
                    Err(match closed {
                        Ok(()) => i.error("TypeError", "The iterator does not provide a 'throw' method"),
                        Err(e) => e,
                    })
                }
                Ok(t) => i.call_function(&t, d[0].clone(), &[thrown]),
                Err(e) => Err(e),
            };
            Ok(async_from_sync_result(i, result))
        };
        let close: Captured = |i, d, _, a| {
            let ret = i.get(&d[0], "return")?;
            let promise = i.new_promise();
            if ret.is_nullish() {
                let r = i.iter_result(a.first().cloned().unwrap_or(Value::Undefined), true);
                i.resolve_promise(&promise, r);
                return Ok(Value::Object(promise));
            }
            match i.call_function(&ret, d[0].clone(), a) {
                Ok(r) => i.resolve_promise(&promise, r),
                Err(e) => i.settle(&promise, e, true),
            }
            Ok(Value::Object(promise))
        };
        let next_fn = self.captured("next", 1, step, alloc::vec![it.clone(), next]);
        let throw_fn = self.captured("throw", 1, throw, alloc::vec![it.clone()]);
        let return_fn = self.captured("return", 1, close, alloc::vec![it]);
        wrapper.define("next", next_fn.clone(), false);
        wrapper.define("throw", throw_fn, false);
        wrapper.define("return", return_fn, false);
        (Value::Object(wrapper), next_fn)
    }

    fn yield_star_step(&mut self, it: &Value, next: &Value, sent: Value, mode: Resume, is_async: bool) -> Thrown<YieldStep> {
        let _ = is_async;
        // Arrays and strings iterated by index (yield* [1, 2]).
        if let Value::Number(_) = next {
            let iter_obj = self.get_iterator(it)?;
            // Switch to a real iterator: rare enough.
            let (i, n) = iter_obj;
            let r = self.call_function(&n, i, &[])?;
            return self.yield_result(r);
        }
        let result = match mode {
            Resume::Next => self.call_function(next, it.clone(), &[sent])?,
            Resume::Throw => {
                let throw = self.get(it, "throw")?;
                if throw.is_nullish() {
                    self.iterator_close(it)?;
                    return self.type_error("The iterator does not provide a 'throw' method");
                }
                self.call_function(&throw, it.clone(), &[sent])?
            }
            Resume::Return => {
                let ret = self.get(it, "return")?;
                if ret.is_nullish() {
                    return Ok(YieldStep::Return(sent));
                }
                let r = self.call_function(&ret, it.clone(), &[sent])?;
                if !r.is_object() {
                    return self.type_error("iterator result is not an object");
                }
                if truthy(&self.get(&r, "done")?) {
                    let v = self.get(&r, "value")?;
                    return Ok(YieldStep::Return(v));
                }
                let v = self.get(&r, "value")?;
                return Ok(YieldStep::Yield(v));
            }
        };
        self.yield_result(result)
    }

    /// An async yield*'s call to the inner iterator: the promise to await,
    /// or (no `return` method to call) how it ends.
    fn yield_star_call(&mut self, it: &Value, next: &Value, sent: Value, mode: Resume) -> Thrown<Result<Value, YieldStep>> {
        let r = match mode {
            Resume::Next => self.call_function(next, it.clone(), &[sent])?,
            Resume::Throw => {
                let throw = self.get(it, "throw")?;
                if throw.is_nullish() {
                    let ret = self.get(it, "return")?;
                    if !ret.is_nullish() {
                        let _ = self.call_function(&ret, it.clone(), &[]);
                    }
                    return self.type_error("The iterator does not provide a 'throw' method");
                }
                self.call_function(&throw, it.clone(), &[sent])?
            }
            Resume::Return => {
                let ret = self.get(it, "return")?;
                if ret.is_nullish() {
                    return Ok(Err(YieldStep::Return(sent)));
                }
                self.call_function(&ret, it.clone(), &[sent])?
            }
        };
        Ok(Ok(r))
    }

    fn yield_result(&mut self, result: Value) -> Thrown<YieldStep> {
        if !result.is_object() {
            let what = self.display(&result);
            return self.type_error(format!("Iterator result {what} is not an object"));
        }
        let done = truthy(&self.get(&result, "done")?);
        let v = self.get(&result, "value")?;
        Ok(if done { YieldStep::Done(v) } else { YieldStep::Yield(v) })
    }

    fn set_return_value(&mut self, v: Value) {
        // The generator being run is the one whose frame is on top; its
        // object keeps the value for when the signal reaches the top.
        self.pending_return = Some(v);
    }

    fn for_in_iterator(&mut self, v: &Value) -> Thrown<Value> {
        let object = match v {
            Value::Undefined | Value::Null => return Ok(Value::Undefined),
            Value::Object(o) => o.clone(),
            other => self.to_object(other)?,
        };
        let mut keys: Vec<PropKey> = Vec::new();
        // Keys met so far (enumerable or not: they hide the prototypes'),
        // only kept once a prototype has keys of its own to check.
        let mut seen: Vec<PropKey> = Vec::new();
        // The first object's keys, until then.
        let mut first_keys: Vec<(PropKey, bool)> = Vec::new();
        let mut first = true;
        let mut current = Some(object.clone());
        while let Some(o) = current {
            // Prototypes with nothing enumerable (Object.prototype, most
            // often) all the way up add nothing: stop.
            if !first && nothing_enumerable_from(&o) {
                break;
            }
            // Ordinary objects' keys straight from their table.
            let quick = {
                let b = o.borrow();
                if matches!(b.kind, Kind::Plain | Kind::Error | Kind::Function(_) | Kind::Date(_) | Kind::RegExp(_) | Kind::Map(_) | Kind::Set(_) | Kind::Promise(_)) {
                    let mut own: Vec<(PropKey, bool)> = Vec::with_capacity(b.props.len());
                    b.props.each(|k, f, _| {
                        if !k.is_symbol() {
                            own.push((k.clone(), f & shape::ENUMERABLE != 0));
                        }
                    });
                    Some(own)
                } else {
                    None
                }
            };
            let own: Vec<(PropKey, bool)> = match quick {
                Some(mut own) => {
                    // Index keys first, in order.
                    if own.iter().any(|(k, _)| matches!(k, PropKey::Index(_))) {
                        own.sort_by_key(|(k, _)| match k {
                            PropKey::Index(i) => (0, *i),
                            _ => (1, 0),
                        });
                    }
                    own
                }
                None => {
                    let mut own = Vec::new();
                    for k in self.own_keys(&o)? {
                        if k.is_symbol() {
                            continue;
                        }
                        let enumerable = matches!(self.get_own_property(&o, &k)?, Some(d) if d.enumerable == Some(true));
                        own.push((k, enumerable));
                    }
                    own
                }
            };
            if first {
                first = false;
                keys.reserve(own.len());
                for (k, enumerable) in &own {
                    if *enumerable {
                        keys.push(k.clone());
                    }
                }
                first_keys = own;
            } else if !own.is_empty() {
                if !first_keys.is_empty() {
                    seen = core::mem::take(&mut first_keys).into_iter().map(|(k, _)| k).collect();
                }
                for (k, enumerable) in own {
                    if seen.contains(&k) {
                        continue;
                    }
                    if enumerable {
                        keys.push(k.clone());
                    }
                    seen.push(k);
                }
            }
            current = self.get_prototype_of(&o)?;
        }
        let it = Obj(Rc::new(core::cell::RefCell::new(Object::with_props(None, Kind::ForIn(Box::new(ForInData { object, keys, at: 0 })), Props::new(self.names.no_proto_shape.clone())))));
        Ok(Value::Object(it))
    }

    fn for_in_next(&mut self, it: &Value) -> Thrown<Option<Value>> {
        let Value::Object(it) = it else { return Ok(None) };
        loop {
            let (object, key) = {
                let mut b = it.borrow_mut();
                let Kind::ForIn(data) = &mut b.kind else { return Ok(None) };
                if data.at >= data.keys.len() {
                    return Ok(None);
                }
                data.at += 1;
                (data.object.clone(), data.keys[data.at - 1].clone())
            };
            // Keys deleted since aren't visited.
            if self.has_key(&object, &key)? {
                return Ok(Some(key.to_value()));
            }
        }
    }

    // Generators.

    /// Resumes a generator: `next(value)`, `throw(value)` or
    /// `return(value)`. Returns the iterator result.
    pub fn resume_generator(&mut self, gen_obj: &Obj, mode: Resume, value: Value) -> Thrown<Value> {
        let (state, saved) = {
            let mut b = gen_obj.borrow_mut();
            let Kind::Generator(g) = &mut b.kind else { return self.type_error("not a generator") };
            if g.state == GenState::Running {
                drop(b);
                return self.type_error("Generator is already running");
            }
            let state = g.state;
            if state == GenState::Completed || (state == GenState::SuspendedStart && mode != Resume::Next) {
                g.state = GenState::Completed;
                g.saved = None;
                (state, None)
            } else {
                g.state = GenState::Running;
                (state, g.saved.take())
            }
        };
        let Some(saved) = saved else {
            return match mode {
                Resume::Next => Ok(self.iter_result(Value::Undefined, true)),
                Resume::Return => Ok(self.iter_result(value, true)),
                Resume::Throw => Err(value),
            };
        };
        let pending = self.resume_frame(saved, state == GenState::SuspendedStart, mode, value);
        let result = self.run_frames(pending);
        self.generator_after(gen_obj, result)
    }

    /// Puts a suspended frame back, ready to carry on as `mode` says;
    /// returns what to throw at it, if anything.
    fn resume_frame(&mut self, saved: SavedFrame, at_start: bool, mode: Resume, value: Value) -> Option<Value> {
        self.attach_frame(saved);
        if at_start {
            return None;
        }
        let (op, base) = {
            let f = self.frames.last().unwrap();
            (f.code.ops.get(f.pc).copied(), f.base)
        };
        if let Some(Op::YieldStar { sent, .. }) = op {
            self.stack[base + sent as usize] = value;
            self.resume_mode = mode;
            return None;
        }
        let prev = {
            let f = self.frames.last().unwrap();
            f.code.ops[f.pc - 1]
        };
        match mode {
            Resume::Next => {
                if let Op::Yield { dst, .. } | Op::Await { dst, .. } = prev {
                    self.stack[base + dst as usize] = value;
                }
                None
            }
            Resume::Throw => Some(value),
            Resume::Return => {
                self.pending_return = Some(value);
                Some(Value::Symbol(self.intrinsics.return_signal.clone()))
            }
        }
    }

    fn generator_after(&mut self, gen_obj: &Obj, result: Thrown<Exit>) -> Thrown<Value> {
        match result {
            Ok(Exit::Yield(v)) => {
                let saved = self.detach_frame();
                if let Kind::Generator(g) = &mut gen_obj.borrow_mut().kind {
                    g.saved = Some(saved);
                    g.state = GenState::SuspendedYield;
                }
                Ok(self.iter_result(v, false))
            }
            Ok(Exit::Return(v)) => {
                self.finish_generator(gen_obj);
                Ok(self.iter_result(v, true))
            }
            Ok(_) => {
                self.finish_generator(gen_obj);
                self.type_error("await isn't allowed in a generator")
            }
            Err(e) => {
                self.finish_generator(gen_obj);
                if matches!(&e, Value::Symbol(s) if s.same(&self.intrinsics.return_signal)) {
                    let v = self.pending_return.take().unwrap_or(Value::Undefined);
                    return Ok(self.iter_result(v, true));
                }
                Err(e)
            }
        }
    }

    fn finish_generator(&mut self, gen_obj: &Obj) {
        if let Kind::Generator(g) = &mut gen_obj.borrow_mut().kind {
            g.state = GenState::Completed;
            g.saved = None;
        }
    }

    // Async functions.

    /// After a run of an async function: settles its promise, or waits for
    /// what it awaits.
    pub(crate) fn async_step(&mut self, state: &Obj, result: Thrown<Exit>) {
        let promise = match &state.borrow().kind {
            Kind::Generator(g) => g.promise.clone(),
            _ => None,
        };
        let Some(promise) = promise else { return };
        match result {
            Ok(Exit::Await(v)) => {
                let saved = self.detach_frame();
                if let Kind::Generator(g) = &mut state.borrow_mut().kind {
                    g.saved = Some(saved);
                }
                self.await_then(state, v);
            }
            Ok(Exit::Return(v)) => self.resolve_promise(&promise, v),
            Ok(_) => {
                let e = self.error("SyntaxError", "yield isn't allowed in an async function");
                self.settle(&promise, e, true);
            }
            Err(e) => self.settle(&promise, e, true),
        }
    }

    /// Waits for `value` to settle, then carries on the async function or
    /// generator in `state`.
    pub(crate) fn await_then(&mut self, state: &Obj, value: Value) {
        let p = match self.promise_resolve_value(value) {
            Ok(p) => p,
            Err(e) => {
                let rejected = self.new_promise();
                self.settle(&rejected, e, true);
                rejected
            }
        };
        let data = vec![Value::Object(state.clone())];
        let on_ok: Captured = |i, d, _, a| {
            if let Value::Object(s) = &d[0] {
                i.resume_async(s, Resume::Next, a.first().cloned().unwrap_or(Value::Undefined));
            }
            Ok(Value::Undefined)
        };
        let on_err: Captured = |i, d, _, a| {
            if let Value::Object(s) = &d[0] {
                i.resume_async(s, Resume::Throw, a.first().cloned().unwrap_or(Value::Undefined));
            }
            Ok(Value::Undefined)
        };
        let ok = self.captured("", 1, on_ok, data.clone());
        let err = self.captured("", 1, on_err, data);
        self.then_internal(&p, ok, err);
    }

    /// Carries on an async function (or async generator) after an await.
    pub(crate) fn resume_async(&mut self, state: &Obj, mode: Resume, value: Value) {
        let (kind, saved) = {
            let mut b = state.borrow_mut();
            let Kind::Generator(g) = &mut b.kind else { return };
            (g.kind, g.saved.take())
        };
        let Some(saved) = saved else { return };
        let pending = self.resume_frame(saved, false, mode, value);
        let result = self.run_frames(pending);
        if kind == GenKind::AsyncGenerator {
            crate::builtins::generator::async_gen_after(self, state, result);
        } else {
            self.async_step(state, result);
        }
    }

    /// Runs the async generator `gen_obj` from its saved frame (resuming as
    /// `mode` says), returning how the run ended.
    pub(crate) fn run_async_gen(&mut self, gen_obj: &Obj, mode: Resume, value: Value) -> Option<Thrown<Exit>> {
        let (state, saved) = {
            let mut b = gen_obj.borrow_mut();
            let Kind::Generator(g) = &mut b.kind else { return None };
            let state = g.state;
            g.state = GenState::Running;
            (state, g.saved.take())
        };
        let saved = saved?;
        let pending = self.resume_frame(saved, state == GenState::SuspendedStart, mode, value);
        Some(self.run_frames(pending))
    }
}

/// An async-from-sync iterator's promise for what the sync iterator's
/// next/throw gave: its value awaited, with its `done`.
fn async_from_sync_result(i: &mut Interp, result: Thrown<Value>) -> Value {
    let promise = i.new_promise();
    let result = match result {
        Ok(r) => r,
        Err(e) => {
            i.settle(&promise, e, true);
            return Value::Object(promise);
        }
    };
    if !result.is_object() {
        let e = i.error("TypeError", "Iterator result is not an object");
        i.settle(&promise, e, true);
        return Value::Object(promise);
    }
    let done = match i.get(&result, "done") {
        Ok(d) => truthy(&d),
        Err(e) => {
            i.settle(&promise, e, true);
            return Value::Object(promise);
        }
    };
    let value = match i.get(&result, "value") {
        Ok(v) => v,
        Err(e) => {
            i.settle(&promise, e, true);
            return Value::Object(promise);
        }
    };
    let awaited = match i.promise_resolve_value(value) {
        Ok(p) => p,
        Err(e) => {
            i.settle(&promise, e, true);
            return Value::Object(promise);
        }
    };
    let wrap: Captured = |i, d, _, a| Ok(i.iter_result(a.first().cloned().unwrap_or(Value::Undefined), crate::interp::truthy(&d[0])));
    let f = i.captured("", 1, wrap, alloc::vec![Value::Bool(done)]);
    Value::Object(i.then(&awaited, f, Value::Undefined))
}

pub(crate) enum YieldStep {
    Done(Value),
    Yield(Value),
    Return(Value),
}

/// Whether a lookup of `key` on an object of this kind can be cached (no
/// special properties that shadow ordinary ones).
fn is_plain_for_cache(kind: &Kind, key: &PropKey) -> bool {
    match kind {
        Kind::Proxy(_) | Kind::Namespace(_) => false,
        Kind::Array(_) | Kind::Boxed(Value::String(_)) => !matches!(key, PropKey::Index(_)) && !matches!(key, PropKey::Str(s) if s.as_str() == "length"),
        Kind::Typed(_) | Kind::Arguments(_) => !matches!(key, PropKey::Index(_)),
        Kind::Function(_) => !matches!(key, PropKey::Str(s) if s.as_str() == "prototype"),
        _ => true,
    }
}

#[inline]
fn compare_numbers(x: f64, y: f64, cmp: Cmp) -> bool {
    match cmp {
        Cmp::Lt => x < y,
        Cmp::Le => x <= y,
        Cmp::Gt => x > y,
        Cmp::Ge => x >= y,
    }
}

/// An object, to read between instructions (when nothing holds it borrowed
/// to change it), without the borrow's count; None if something does.
#[inline(always)]
unsafe fn peek(o: &Obj) -> Option<&Object> {
    // SAFETY: the reference is used only while no code runs that could
    // change the object (the caller copies what it needs out).
    unsafe { o.0.try_borrow_unguarded().ok() }
}

/// Writes a register. A value that holds nothing to free (a number, a
/// boolean...) is overwritten without the call that dropping it takes.
#[inline(always)]
fn put(slot: &mut Value, v: Value) {
    if slot.is_heap() {
        let old = core::mem::replace(slot, v);
        drop_value(old);
    } else {
        // SAFETY: the old value owns nothing, so not dropping it leaks nothing.
        unsafe { core::ptr::write(slot, v) }
    }
}

/// Drops a value, an object's count kept up here (the common case: only
/// an object that goes needs the call).
#[inline(always)]
fn drop_value(v: Value) {
    match v {
        Value::Object(o) => drop(o),
        other => drop(other),
    }
}

macro_rules! arith {
    ($self:ident, $r:ident, $a:ident, $b:ident, $dst:ident, $f:expr, $save:ident, $throw:ident, $tri:ident, $name:expr) => {{
        let v = match (&$r!($a), &$r!($b)) {
            (Value::Number(x), Value::Number(y)) => Value::Number(($f)(*x, *y)),
            (x, y) => {
                let (x, y) = (x.clone(), y.clone());
                $save!();
                $tri!($self.arith_slow(&x, &y, $name))
            }
        };
        put(&mut $r!($dst), v);
    }};
}

macro_rules! int_op {
    ($self:ident, $r:ident, $a:ident, $b:ident, $dst:ident, $f:expr, $save:ident, $throw:ident, $tri:ident, $name:expr) => {{
        let v = match (&$r!($a), &$r!($b)) {
            (Value::Number(x), Value::Number(y)) => Value::Number(($f)(crate::number::to_int32(*x), crate::number::to_int32(*y))),
            (x, y) => {
                let (x, y) = (x.clone(), y.clone());
                $save!();
                $tri!($self.arith_slow(&x, &y, $name))
            }
        };
        put(&mut $r!($dst), v);
    }};
}

use arith;
use int_op;
