//! Promises, the queue of jobs they run from, timers (`setTimeout`,
//! `setInterval`), and the event loop.
//!
//! When a promise settles, the handlers `then` gave it become jobs; jobs
//! run once the script has finished, and timers after them, in the order
//! they're due. `await` suspends its function (its frame is put aside, see
//! [`crate::vm`]) and a job carries it on when what it waits for settles,
//! as browsers do.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use crate::interp::{Interp, Thrown, truthy};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

pub enum Job {
    /// A `then` handler (or passing the outcome on, without one).
    Reaction { handler: Value, argument: Value, next: Option<Obj>, rejected: bool },
    Call { function: Value, this: Value, args: Vec<Value> },
}

pub struct Timer {
    pub id: u32,
    pub due: f64,
    pub callback: Value,
    pub args: Vec<Value>,
    /// For setInterval: how often.
    pub every: Option<f64>,
}

/// The event loop's state.
pub struct Queue {
    pub jobs: VecDeque<Job>,
    pub timers: Vec<Timer>,
    pub next_timer: u32,
    /// Milliseconds the loop has waited, in all.
    pub time: f64,
    /// Rejected promises nothing has handled (yet).
    pub unhandled: Vec<Obj>,
}

impl Default for Queue {
    fn default() -> Self {
        Queue::new()
    }
}

impl Queue {
    pub fn new() -> Queue {
        Queue { jobs: VecDeque::new(), timers: Vec::new(), next_timer: 1, time: 0.0, unhandled: Vec::new() }
    }
}

fn arg(args: &[Value], i: usize) -> Value {
    args.get(i).cloned().unwrap_or(Value::Undefined)
}

impl Interp {
    pub fn new_promise(&self) -> Obj {
        let p = Obj::new(Some(self.protos.promise.clone()), Kind::Promise(PromiseState::Pending(Vec::new())));
        self.gc_track(&p);
        p
    }

    /// The resolve and reject functions for `promise`.
    pub fn resolvers(&self, promise: &Obj) -> (Value, Value) {
        // Both share a flag (in a one-element array): only the first call
        // counts.
        let done = self.array(vec![Value::Bool(false)]);
        let data = vec![Value::Object(promise.clone()), done];
        let resolve: Captured = |i, d, _, a| {
            if first_call(&d[1])
                && let Some(p) = Interp::as_promise(&d[0])
            {
                i.resolve_promise(&p, arg(a, 0));
            }
            Ok(Value::Undefined)
        };
        let reject: Captured = |i, d, _, a| {
            if first_call(&d[1])
                && let Some(p) = Interp::as_promise(&d[0])
            {
                i.settle(&p, arg(a, 0), true);
            }
            Ok(Value::Undefined)
        };
        (self.captured("", 1, resolve, data.clone()), self.captured("", 1, reject, data))
    }

    /// Resolves `promise` with `value`: following it, if it's a promise or
    /// has a `then`.
    pub fn resolve_promise(&mut self, promise: &Obj, value: Value) {
        if let Value::Object(o) = &value {
            if o.same(promise) {
                let error = self.error("TypeError", "Chaining cycle detected for promise #<Promise>");
                return self.settle(promise, error, true);
            }
            let then = match self.get(&value, "then") {
                Ok(then) => then,
                Err(thrown) => return self.settle(promise, thrown, true),
            };
            if then.is_callable() {
                let (resolve, reject) = self.resolvers(promise);
                self.queue.jobs.push_back(Job::Call { function: then, this: value, args: vec![resolve, reject] });
                return;
            }
        }
        self.settle(promise, value, false);
    }

    /// Fulfils or rejects `promise`, if it hasn't settled yet, and queues
    /// what was waiting on it.
    pub fn settle(&mut self, promise: &Obj, value: Value, rejected: bool) {
        let reactions = {
            let mut b = promise.borrow_mut();
            let Kind::Promise(state) = &mut b.kind else { return };
            if !matches!(state, PromiseState::Pending(_)) {
                return;
            }
            let settled = if rejected { PromiseState::Rejected(value.clone()) } else { PromiseState::Fulfilled(value.clone()) };
            match core::mem::replace(state, settled) {
                PromiseState::Pending(reactions) => reactions,
                _ => Vec::new(),
            }
        };
        if rejected && reactions.is_empty() {
            self.queue.unhandled.push(promise.clone());
        }
        for reaction in reactions {
            let handler = if rejected { reaction.rejected } else { reaction.fulfilled };
            self.queue.jobs.push_back(Job::Reaction { handler, argument: value.clone(), next: reaction.next, rejected });
        }
    }

    /// `promise.then(fulfilled, rejected)`: the promise their result
    /// settles.
    pub fn then(&mut self, promise: &Obj, fulfilled: Value, rejected: Value) -> Obj {
        let next = self.new_promise();
        self.add_reaction(promise, fulfilled, rejected, Some(next.clone()));
        next
    }

    /// As `then`, without a promise for the result (`await` uses it).
    pub(crate) fn then_internal(&mut self, promise: &Obj, fulfilled: Value, rejected: Value) {
        self.add_reaction(promise, fulfilled, rejected, None);
    }

    fn add_reaction(&mut self, promise: &Obj, fulfilled: Value, rejected: Value, next: Option<Obj>) {
        let settled = {
            let mut b = promise.borrow_mut();
            match &mut b.kind {
                Kind::Promise(PromiseState::Pending(reactions)) => {
                    reactions.push(Reaction { fulfilled: fulfilled.clone(), rejected: rejected.clone(), next: next.clone() });
                    None
                }
                Kind::Promise(PromiseState::Fulfilled(value)) => Some((value.clone(), false)),
                Kind::Promise(PromiseState::Rejected(value)) => Some((value.clone(), true)),
                _ => None,
            }
        };
        if let Some((value, was_rejected)) = settled {
            if was_rejected {
                self.queue.unhandled.retain(|p| !p.same(promise));
            }
            let handler = if was_rejected { rejected } else { fulfilled };
            self.queue.jobs.push_back(Job::Reaction { handler, argument: value, next, rejected: was_rejected });
        }
    }

    /// `Promise.resolve(value)`.
    pub fn promise_of(&mut self, value: Value) -> Obj {
        if let Some(promise) = Interp::as_promise(&value) {
            return promise;
        }
        let promise = self.new_promise();
        self.resolve_promise(&promise, value);
        promise
    }

    /// PromiseResolve for `await`: the promise itself, or a new one.
    pub(crate) fn promise_resolve_value(&mut self, value: Value) -> Thrown<Obj> {
        if let Some(p) = Interp::as_promise(&value) {
            let is_plain = p.borrow().proto.as_ref().is_some_and(|q| q.same(&self.protos.promise));
            if is_plain {
                return Ok(p);
            }
        }
        Ok(self.promise_of(value))
    }

    /// Runs the next job. Returns whether there was one.
    pub fn run_job(&mut self) -> Thrown<bool> {
        let Some(job) = self.queue.jobs.pop_front() else { return Ok(false) };
        match job {
            Job::Reaction { handler, argument, next, rejected } => {
                if handler.is_callable() {
                    let result = self.call(&handler, Value::Undefined, vec![argument]);
                    if let Some(next) = next {
                        match result {
                            Ok(value) => self.resolve_promise(&next, value),
                            Err(thrown) => self.settle(&next, thrown, true),
                        }
                    } else if let Err(thrown) = result {
                        return Err(thrown);
                    }
                } else if let Some(next) = next {
                    if rejected {
                        self.settle(&next, argument, true);
                    } else {
                        self.resolve_promise(&next, argument);
                    }
                }
            }
            Job::Call { function, this, args } => {
                self.call(&function, this, args)?;
            }
        }
        Ok(true)
    }

    /// Runs the timer due first, after waiting for it. Returns whether
    /// there was one.
    pub fn run_timer(&mut self) -> Thrown<bool> {
        self.run_timer_waiting(true)
    }

    /// Runs the timer due first: waiting for it if `wait`, or only if it's
    /// due already.
    fn run_timer_waiting(&mut self, wait: bool) -> Thrown<bool> {
        let Some(next) = self.queue.timers.iter().enumerate().min_by(|a, b| a.1.due.total_cmp(&b.1.due).then(a.1.id.cmp(&b.1.id))).map(|(i, _)| i) else { return Ok(false) };
        if !wait && self.queue.timers[next].due > self.queue.time {
            return Ok(false);
        }
        let timer = self.queue.timers.remove(next);
        if timer.due > self.queue.time {
            (self.wait)(timer.due - self.queue.time);
            self.queue.time = timer.due;
        }
        if let Some(every) = timer.every {
            self.queue.timers.push(Timer { id: timer.id, due: self.queue.time + every.max(1.0), callback: timer.callback.clone(), args: timer.args.clone(), every: Some(every) });
        }
        if timer.callback.is_callable() {
            self.call(&timer.callback, Value::Undefined, timer.args)?;
        } else if let Value::String(code) = &timer.callback {
            // setTimeout("code"): run as a script.
            let code = code.clone();
            self.run_script(&code, "")?;
        }
        Ok(true)
    }

    /// Runs jobs and timers until there are none left. What goes wrong in
    /// them is reported (with `print`), as a console would.
    pub fn run_event_loop(&mut self) {
        loop {
            let ran = match self.run_job() {
                Ok(true) => true,
                Ok(false) => match self.run_timer_waiting(!self.hold_timers) {
                    Ok(ran) => ran,
                    Err(thrown) => {
                        self.report(&thrown, "Uncaught");
                        true
                    }
                },
                Err(thrown) => {
                    self.report(&thrown, "Uncaught");
                    true
                }
            };
            if self.out_of_steps() {
                self.queue.jobs.clear();
                self.queue.timers.clear();
                (self.print)("(stopped: the script ran for too long)");
                break;
            }
            if !ran {
                break;
            }
        }
        self.report_unhandled();
    }

    fn report_unhandled(&mut self) {
        for promise in core::mem::take(&mut self.queue.unhandled) {
            let reason = match &promise.borrow().kind {
                Kind::Promise(PromiseState::Rejected(reason)) => Some(reason.clone()),
                _ => None,
            };
            if let Some(reason) = reason {
                self.report(&reason, "Uncaught (in promise)");
            }
        }
    }

    /// For a host whose timers wait (`hold_timers`): runs the jobs, and
    /// the timers due by `now` (milliseconds since it began), with a fresh
    /// count of steps. Returns when the next timer is due, if any.
    pub fn run_ready(&mut self, now: f64) -> Option<f64> {
        if now > self.queue.time {
            self.queue.time = now;
        }
        self.reset_steps();
        self.run_event_loop();
        self.queue.timers.iter().map(|t| t.due).min_by(f64::total_cmp)
    }

    /// Waits for a promise (a script's top-level `await`): runs jobs and
    /// timers until it settles.
    pub fn await_value(&mut self, value: Value) -> Thrown<Value> {
        let promise = match &value {
            Value::Object(_) => self.promise_of(value),
            _ => return Ok(value),
        };
        loop {
            let state = match &promise.borrow().kind {
                Kind::Promise(PromiseState::Fulfilled(v)) => Some(Ok(v.clone())),
                Kind::Promise(PromiseState::Rejected(v)) => Some(Err(v.clone())),
                _ => None,
            };
            match state {
                Some(Ok(value)) => return Ok(value),
                Some(Err(reason)) => {
                    self.queue.unhandled.retain(|p| !p.same(&promise));
                    return Err(reason);
                }
                None => {}
            }
            let ran = match self.run_job() {
                Ok(ran) => ran,
                Err(thrown) => {
                    self.report(&thrown, "Uncaught");
                    true
                }
            };
            if ran {
                continue;
            }
            match self.run_timer() {
                Ok(true) => {}
                Ok(false) => {
                    // Nothing left here: the host may have work pending.
                    let keep_waiting = match self.idle.take() {
                        Some(mut idle) => {
                            let more = idle(self);
                            if self.idle.is_none() {
                                self.idle = Some(idle);
                            }
                            more
                        }
                        None => false,
                    };
                    if !keep_waiting {
                        return self.throw("Error", "await is waiting for a promise that nothing will ever settle");
                    }
                }
                Err(thrown) => self.report(&thrown, "Uncaught"),
            }
            if self.out_of_steps() {
                return self.throw("RangeError", "the script ran for too long, so it was stopped");
            }
        }
    }
}

fn first_call(flag: &Value) -> bool {
    if let Value::Object(o) = flag
        && let Kind::Array(items) = &mut o.borrow_mut().kind
    {
        if truthy(&items[0]) {
            return false;
        }
        items[0] = Value::Bool(true);
    }
    true
}

/// The Promise constructor and its methods, and the timer functions.
pub fn install(interp: &mut Interp) {
    use crate::builtins::{method, setup_constructor};
    let proto = interp.protos.promise.clone();
    let constructor = interp.native("Promise", 1, |i, this, a| {
        let executor = arg(a, 0);
        if i.new_target.is_undefined() {
            return i.type_error("Promise constructor cannot be invoked without 'new'");
        }
        let Value::Object(promise) = this else { return i.type_error("Promise constructor cannot be invoked without 'new'") };
        if !executor.is_callable() {
            let what = i.display(&executor);
            return i.type_error(format!("Promise resolver {what} is not a function"));
        }
        promise.borrow_mut().kind = Kind::Promise(PromiseState::Pending(Vec::new()));
        let (resolve, reject) = i.resolvers(promise);
        if let Err(thrown) = i.call(&executor, Value::Undefined, vec![resolve, reject.clone()]) {
            i.call(&reject, Value::Undefined, vec![thrown])?;
        }
        Ok(this.clone())
    });
    interp.intrinsics.promise_ctor = constructor.clone();
    setup_constructor(interp, &constructor, &proto, "Promise");
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("Promise"), shape::CONFIGURABLE);
    method(interp, &proto, "then", 2, |i, this, a| {
        let Some(promise) = Interp::as_promise(this) else { return i.type_error("Method Promise.prototype.then called on incompatible receiver") };
        let next = i.then(&promise, arg(a, 0), arg(a, 1));
        Ok(Value::Object(next))
    });
    method(interp, &proto, "catch", 1, |i, this, a| i.invoke(this, "then", vec![Value::Undefined, arg(a, 0)]));
    method(interp, &proto, "finally", 1, |i, this, a| {
        let callback = arg(a, 0);
        if !callback.is_callable() {
            return i.invoke(this, "then", vec![callback.clone(), callback]);
        }
        // Runs the callback, then passes the outcome on (or what the
        // callback threw).
        let on_fulfilled: Captured = |i, d, _, a| {
            let result = i.call(&d[0], Value::Undefined, Vec::new())?;
            let p = i.promise_of(result);
            let value = arg(a, 0);
            let give: Captured = |_, d, _, _| Ok(d[0].clone());
            let f = i.captured("", 0, give, vec![value]);
            Ok(Value::Object(i.then(&p, f, Value::Undefined)))
        };
        let on_rejected: Captured = |i, d, _, a| {
            let result = i.call(&d[0], Value::Undefined, Vec::new())?;
            let p = i.promise_of(result);
            let reason = arg(a, 0);
            let rethrow: Captured = |_, d, _, _| Err(d[0].clone());
            let f = i.captured("", 0, rethrow, vec![reason]);
            Ok(Value::Object(i.then(&p, f, Value::Undefined)))
        };
        let f = i.captured("", 1, on_fulfilled, vec![callback.clone()]);
        let r = i.captured("", 1, on_rejected, vec![callback]);
        i.invoke(this, "then", vec![f, r])
    });
    method(interp, &constructor, "resolve", 1, |i, this, a| {
        if !this.is_object() {
            return i.type_error("PromiseResolve called on non-object");
        }
        promise_resolve_with(i, this, arg(a, 0))
    });
    method(interp, &constructor, "reject", 1, |i, this, a| {
        let cap = new_capability(i, this)?;
        i.call(&cap.reject, Value::Undefined, vec![arg(a, 0)])?;
        Ok(cap.promise)
    });
    method(interp, &constructor, "withResolvers", 0, |i, this, _| {
        let cap = new_capability(i, this)?;
        let o = i.object();
        o.define("promise", cap.promise, true);
        o.define("resolve", cap.resolve, true);
        o.define("reject", cap.reject, true);
        Ok(Value::Object(o))
    });
    method(interp, &constructor, "try", 1, |i, this, a| {
        if !this.is_object() {
            return i.type_error("Promise.try called on non-object");
        }
        let cap = new_capability(i, this)?;
        let rest = a.get(1..).map(<[Value]>::to_vec).unwrap_or_default();
        match i.call(&arg(a, 0), Value::Undefined, rest) {
            Ok(v) => i.call(&cap.resolve, Value::Undefined, vec![v])?,
            Err(e) => i.call(&cap.reject, Value::Undefined, vec![e])?,
        };
        Ok(cap.promise)
    });
    method(interp, &constructor, "all", 1, |i, this, a| combine(i, this, &arg(a, 0), Combine::All));
    method(interp, &constructor, "allSettled", 1, |i, this, a| combine(i, this, &arg(a, 0), Combine::AllSettled));
    method(interp, &constructor, "any", 1, |i, this, a| combine(i, this, &arg(a, 0), Combine::Any));
    method(interp, &constructor, "race", 1, |i, this, a| combine(i, this, &arg(a, 0), Combine::Race));
    let species = interp.native("get [Symbol.species]", 0, |_, this, _| Ok(this.clone()));
    interp.define_accessor_key(&constructor, PropKey::Sym(interp.sym.species.clone()), Some(Value::Object(species)), None, false);
    interp.global.define("Promise", Value::Object(constructor), false);

    let global = interp.global.clone();
    method(interp, &global, "setTimeout", 2, |i, _, a| add_timer(i, a, false));
    method(interp, &global, "setInterval", 2, |i, _, a| add_timer(i, a, true));
    method(interp, &global, "clearTimeout", 1, clear_timer);
    method(interp, &global, "clearInterval", 1, clear_timer);
    method(interp, &global, "queueMicrotask", 1, |i, _, a| {
        let callback = arg(a, 0);
        if !callback.is_callable() {
            return i.type_error("The callback provided as parameter 1 is not a function.");
        }
        i.queue.jobs.push_back(Job::Call { function: callback, this: Value::Undefined, args: Vec::new() });
        Ok(Value::Undefined)
    });
}

fn add_timer(interp: &mut Interp, args: &[Value], repeat: bool) -> Thrown<Value> {
    let callback = arg(args, 0);
    let delay = match args.get(1) {
        Some(v) => interp.to_number(v)?,
        None => 0.0,
    };
    let delay = if delay.is_nan() || delay < 0.0 { 0.0 } else { delay };
    let id = interp.queue.next_timer;
    interp.queue.next_timer += 1;
    let extra = args.get(2..).map(<[Value]>::to_vec).unwrap_or_default();
    let due = interp.queue.time + delay;
    interp.queue.timers.push(Timer { id, due, callback, args: extra, every: repeat.then_some(delay) });
    Ok(Value::Number(id as f64))
}

fn clear_timer(interp: &mut Interp, _: &Value, args: &[Value]) -> Thrown<Value> {
    if let Some(Value::Number(n)) = args.first() {
        let id = *n as u32;
        interp.queue.timers.retain(|t| t.id != id);
    }
    Ok(Value::Undefined)
}

/// A promise and the functions that settle it (made by any constructor
/// that works like Promise).
struct Capability {
    promise: Value,
    resolve: Value,
    reject: Value,
}

/// NewPromiseCapability(C): `new C(executor)`, keeping the functions the
/// executor is given.
fn new_capability(i: &mut Interp, c: &Value) -> Thrown<Capability> {
    if let Value::Object(o) = c
        && o.same(&i.intrinsics.promise_ctor)
    {
        let p = i.new_promise();
        let (resolve, reject) = i.resolvers(&p);
        return Ok(Capability { promise: Value::Object(p), resolve, reject });
    }
    if !i.is_constructor(c) {
        return i.type_error("Promise capability: not a constructor");
    }
    let slots = i.array(vec![Value::Undefined, Value::Undefined]);
    let executor: Captured = |i, d, _, a| {
        let Value::Object(o) = &d[0] else { return Ok(Value::Undefined) };
        let set = matches!(&o.borrow().kind, Kind::Array(items) if !items[0].is_undefined() || !items[1].is_undefined());
        if set {
            return i.type_error("Promise executor has already been invoked with non-undefined arguments");
        }
        if let Kind::Array(items) = &mut o.borrow_mut().kind {
            items[0] = arg(a, 0);
            items[1] = arg(a, 1);
        }
        Ok(Value::Undefined)
    };
    let executor = i.captured("", 2, executor, vec![slots.clone()]);
    let promise = i.construct(c, vec![executor])?;
    let (resolve, reject) = match &slots {
        Value::Object(o) => match &o.borrow().kind {
            Kind::Array(items) => (items[0].clone(), items[1].clone()),
            _ => (Value::Undefined, Value::Undefined),
        },
        _ => (Value::Undefined, Value::Undefined),
    };
    if !resolve.is_callable() || !reject.is_callable() {
        return i.type_error("Promise resolve or reject function is not callable");
    }
    Ok(Capability { promise, resolve, reject })
}

/// PromiseResolve(C, x): x if it's already one of C's promises, else a
/// new one of C's resolved with x.
fn promise_resolve_with(i: &mut Interp, c: &Value, x: Value) -> Thrown<Value> {
    if Interp::as_promise(&x).is_some() {
        let ctor = i.get(&x, "constructor")?;
        if crate::interp::strict_equals(&ctor, c) {
            return Ok(x);
        }
    }
    let cap = new_capability(i, c)?;
    i.call(&cap.resolve, Value::Undefined, vec![x])?;
    Ok(cap.promise)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Combine {
    All,
    AllSettled,
    Any,
    Race,
}

/// Promise.all, allSettled, any and race, as the standard has them: each
/// item goes through `C.resolve` and its `then`, one at a time.
fn combine(i: &mut Interp, c: &Value, iterable: &Value, how: Combine) -> Thrown<Value> {
    let cap = new_capability(i, c)?;
    let promise = cap.promise.clone();
    // Errors before the loop or in it reject the promise.
    macro_rules! reject_with {
        ($e:expr) => {{
            let e = $e;
            i.call(&cap.reject, Value::Undefined, vec![e])?;
            return Ok(promise);
        }};
    }
    let resolve_fn = match i.get(c, "resolve") {
        Ok(f) => f,
        Err(e) => reject_with!(e),
    };
    if !resolve_fn.is_callable() {
        reject_with!(i.error("TypeError", "Promise resolve is not a function"));
    }
    let (iter, next) = match i.get_iterator(iterable) {
        Ok(x) => x,
        Err(e) => reject_with!(e),
    };
    // Shared by the element functions: the values so far, and how many
    // are still to come (one more while the loop runs).
    let values = i.array(Vec::new());
    let remaining = i.array(vec![Value::Number(1.0)]);
    let mut index = 0usize;
    loop {
        let item = match i.iterator_step(&iter, &next) {
            Ok(Some(v)) => v,
            Ok(None) => break,
            Err(e) => reject_with!(e),
        };
        if how != Combine::Race {
            if let Value::Object(o) = &values
                && let Kind::Array(items) = &mut o.borrow_mut().kind
            {
                items.push(Value::Undefined);
            }
            bump(&remaining, 1.0);
        }
        let next_promise = match i.call(&resolve_fn, c.clone(), vec![item]) {
            Ok(p) => p,
            Err(e) => {
                let _ = i.iterator_close(&iter);
                reject_with!(e)
            }
        };
        // Each element's functions share one "already called" flag.
        let called = i.array(vec![Value::Bool(false)]);
        let element = |i: &mut Interp, settle: &Value, kind: f64| {
            let data = vec![values.clone(), remaining.clone(), settle.clone(), Value::Number(index as f64), Value::Number(kind), called.clone()];
            i.captured("", 1, element_fn, data)
        };
        let (on_fulfilled, on_rejected) = match how {
            Combine::Race => (cap.resolve.clone(), cap.reject.clone()),
            Combine::All => (element(i, &cap.resolve, 0.0), cap.reject.clone()),
            Combine::AllSettled => (element(i, &cap.resolve, 1.0), element(i, &cap.resolve, 2.0)),
            Combine::Any => (cap.resolve.clone(), element(i, &cap.reject, 3.0)),
        };
        if let Err(e) = i.invoke(&next_promise, "then", vec![on_fulfilled, on_rejected]) {
            let _ = i.iterator_close(&iter);
            reject_with!(e)
        }
        index += 1;
    }
    if how != Combine::Race && bump(&remaining, -1.0) == 0.0 {
        let list = array_items(&values);
        let done = if how == Combine::Any {
            let errors = i.array(list);
            let error = aggregate_error(i, errors);
            i.call(&cap.reject, Value::Undefined, vec![error])
        } else {
            let all = i.array(list);
            i.call(&cap.resolve, Value::Undefined, vec![all])
        };
        if let Err(e) = done {
            reject_with!(e)
        }
    }
    Ok(promise)
}

/// Adds `by` to the count in a one-element array; the new count.
fn bump(counter: &Value, by: f64) -> f64 {
    if let Value::Object(o) = counter
        && let Kind::Array(items) = &mut o.borrow_mut().kind
    {
        let n = match items[0] {
            Value::Number(n) => n + by,
            _ => by,
        };
        items[0] = Value::Number(n);
        return n;
    }
    0.0
}

fn array_items(array: &Value) -> Vec<Value> {
    match array {
        Value::Object(o) => match &o.borrow().kind {
            Kind::Array(items) => items.clone(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

/// One element's resolve (or reject) function for Promise.all, allSettled
/// and any. d: values, remaining, the capability's function to call at the
/// end, index, kind (0 value, 1 fulfilled record, 2 rejected record, 3 an
/// error for any), "already called" flag.
fn element_fn(i: &mut Interp, d: &[Value], _: &Value, a: &[Value]) -> Thrown<Value> {
    if !first_call(&d[5]) {
        return Ok(Value::Undefined);
    }
    let index = match d[3] {
        Value::Number(n) => n as usize,
        _ => 0,
    };
    let kind = match d[4] {
        Value::Number(n) => n as u8,
        _ => 0,
    };
    let value = arg(a, 0);
    let entry = match kind {
        1 | 2 => {
            let o = i.object();
            o.define("status", Value::str(if kind == 1 { "fulfilled" } else { "rejected" }), true);
            o.define(if kind == 1 { "value" } else { "reason" }, value, true);
            Value::Object(o)
        }
        _ => value,
    };
    if let Value::Object(r) = &d[0]
        && let Kind::Array(items) = &mut r.borrow_mut().kind
        && index < items.len()
    {
        items[index] = entry;
    }
    if bump(&d[1], -1.0) == 0.0 {
        let list = array_items(&d[0]);
        let result = i.array(list);
        let result = if kind == 3 { aggregate_error(i, result) } else { result };
        return i.call(&d[2], Value::Undefined, vec![result]);
    }
    Ok(Value::Undefined)
}

fn aggregate_error(interp: &Interp, errors: Value) -> Value {
    let error = interp.error("AggregateError", "All promises were rejected");
    if let Value::Object(o) = &error {
        o.define("errors", errors, false);
    }
    error
}

#[allow(dead_code)]
fn unused(_: JsStr) {}
