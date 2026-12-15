//! Promises, the queue of jobs they run from, timers (`setTimeout`,
//! `setInterval`), and waiting for a promise (`await`).
//!
//! When a promise settles, the handlers `then` gave it become jobs; jobs
//! run once the script has finished, and timers after them, in the order
//! they're due. `await` doesn't pause its function: it runs jobs and timers
//! until what it waits for settles, then carries on. That gives the same
//! results for ordinary code; what differs is the order: code after an
//! async call runs once the call has finished, not while it waits.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::vec;
use alloc::vec::Vec;

use crate::interp::{Interp, Thrown};
use crate::value::*;

pub enum Job {
    /// A `then` handler (or passing the outcome on, without one).
    Reaction { handler: Value, argument: Value, next: Obj, rejected: bool },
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
        Obj::new(Some(self.protos.promise.clone()), Kind::Promise(PromiseState::Pending(Vec::new())))
    }

    pub fn as_promise(value: &Value) -> Option<Obj> {
        match value {
            Value::Object(o) if matches!(o.borrow().kind, Kind::Promise(_)) => Some(o.clone()),
            _ => None,
        }
    }

    /// A native function with values of its own.
    pub fn captured(&self, name: &str, length: usize, f: Captured, data: Vec<Value>) -> Value {
        let function = Obj::new(Some(self.protos.function.clone()), Kind::Function(Func::Captured { f, data }));
        function.define("name", Value::str(name), false);
        function.define("length", Value::Number(length as f64), false);
        Value::Object(function)
    }

    /// The resolve and reject functions for `promise`.
    pub fn resolvers(&self, promise: &Obj) -> (Value, Value) {
        let data = vec![Value::Object(promise.clone())];
        let resolve: Captured = |i, d, _, a| {
            if let Some(p) = Interp::as_promise(&d[0]) {
                i.resolve_promise(&p, arg(a, 0));
            }
            Ok(Value::Undefined)
        };
        let reject: Captured = |i, d, _, a| {
            if let Some(p) = Interp::as_promise(&d[0]) {
                i.settle(&p, arg(a, 0), true);
            }
            Ok(Value::Undefined)
        };
        (self.captured("resolve", 1, resolve, data.clone()), self.captured("reject", 1, reject, data))
    }

    /// Resolves `promise` with `value`: following it, if it's a promise or
    /// has a `then`.
    pub fn resolve_promise(&mut self, promise: &Obj, value: Value) {
        if let Value::Object(o) = &value {
            if o.same(promise) {
                let error = self.error("TypeError", "Chaining cycle detected for promise");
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
            self.queue.jobs.push_back(Job::Reaction { handler, argument: value, next: next.clone(), rejected: was_rejected });
        }
        next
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

    /// Runs the next job. Returns whether there was one.
    pub fn run_job(&mut self) -> Thrown<bool> {
        let Some(job) = self.queue.jobs.pop_front() else { return Ok(false) };
        match job {
            Job::Reaction { handler, argument, next, rejected } => {
                if handler.is_callable() {
                    match self.call(&handler, Value::Undefined, vec![argument]) {
                        Ok(value) => self.resolve_promise(&next, value),
                        Err(thrown) => self.settle(&next, thrown, true),
                    }
                } else if rejected {
                    self.settle(&next, argument, true);
                } else {
                    self.resolve_promise(&next, argument);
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
        self.call(&timer.callback, Value::Undefined, timer.args)?;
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
    /// count of statements. Returns when the next timer is due, if any.
    pub fn run_ready(&mut self, now: f64) -> Option<f64> {
        if now > self.queue.time {
            self.queue.time = now;
        }
        self.reset_steps();
        self.run_event_loop();
        self.queue.timers.iter().map(|t| t.due).min_by(f64::total_cmp)
    }

    /// Reports something thrown and not caught, as a console would.
    pub fn report(&mut self, thrown: &Value, prefix: &str) {
        let text = self.describe(thrown);
        let text = text.strip_prefix("Uncaught ").unwrap_or(&text);
        let line = format!("{prefix} {text}");
        (self.print)(&line);
    }

    /// `await value`: runs jobs and timers until it settles.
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
            if !self.run_job()? && !self.run_timer()? {
                return self.throw("Error", "await is waiting for a promise that nothing will ever settle");
            }
        }
    }
}

/// The Promise constructor and its methods, and the timer functions.
pub fn install(interp: &mut Interp) {
    let proto = interp.protos.promise.clone();
    let constructor = interp.native("Promise", 1, |i, this, a| {
        let executor = arg(a, 0);
        let Value::Object(promise) = this else { return i.throw("TypeError", "Promise constructor cannot be invoked without 'new'") };
        if promise.same(&i.global) || !executor.is_callable() {
            return i.throw("TypeError", "Promise resolver is not a function");
        }
        promise.borrow_mut().kind = Kind::Promise(PromiseState::Pending(Vec::new()));
        let (resolve, reject) = i.resolvers(promise);
        if let Err(thrown) = i.call(&executor, Value::Undefined, vec![resolve, reject]) {
            i.settle(promise, thrown, true);
        }
        Ok(this.clone())
    });
    constructor.define("prototype", Value::Object(proto.clone()), false);
    proto.define("constructor", Value::Object(constructor.clone()), false);
    interp.global.define("Promise", Value::Object(constructor.clone()), false);

    let method = |interp: &Interp, target: &Obj, name: &str, length: usize, f: Native| {
        target.define(name, Value::Object(interp.native(name, length, f)), false);
    };
    method(interp, &proto, "then", 2, |i, this, a| {
        let promise = Interp::as_promise(this).ok_or_else(|| i.error("TypeError", "then was called on something that isn't a promise"))?;
        Ok(Value::Object(i.then(&promise, arg(a, 0), arg(a, 1))))
    });
    method(interp, &proto, "catch", 1, |i, this, a| {
        let promise = Interp::as_promise(this).ok_or_else(|| i.error("TypeError", "catch was called on something that isn't a promise"))?;
        Ok(Value::Object(i.then(&promise, Value::Undefined, arg(a, 0))))
    });
    method(interp, &proto, "finally", 1, |i, this, a| {
        let promise = Interp::as_promise(this).ok_or_else(|| i.error("TypeError", "finally was called on something that isn't a promise"))?;
        let callback = vec![arg(a, 0)];
        let on_fulfilled: Captured = |i, d, _, a| {
            if d[0].is_callable() {
                i.call(&d[0], Value::Undefined, Vec::new())?;
            }
            Ok(arg(a, 0))
        };
        let on_rejected: Captured = |i, d, _, a| {
            if d[0].is_callable() {
                i.call(&d[0], Value::Undefined, Vec::new())?;
            }
            Err(arg(a, 0))
        };
        let fulfilled = i.captured("", 1, on_fulfilled, callback.clone());
        let rejected = i.captured("", 1, on_rejected, callback);
        Ok(Value::Object(i.then(&promise, fulfilled, rejected)))
    });
    method(interp, &constructor, "resolve", 1, |i, _, a| Ok(Value::Object(i.promise_of(arg(a, 0)))));
    method(interp, &constructor, "reject", 1, |i, _, a| {
        let promise = i.new_promise();
        i.settle(&promise, arg(a, 0), true);
        Ok(Value::Object(promise))
    });
    method(interp, &constructor, "withResolvers", 0, |i, _, _| {
        let promise = i.new_promise();
        let (resolve, reject) = i.resolvers(&promise);
        let result = i.object();
        result.define("promise", Value::Object(promise), true);
        result.define("resolve", resolve, true);
        result.define("reject", reject, true);
        Ok(Value::Object(result))
    });
    // all, allSettled, any and race: each item's outcome goes into a
    // shared record (an array of results, and how many are still to come).
    method(interp, &constructor, "all", 1, |i, _, a| combine(i, &arg(a, 0), Combine::All));
    method(interp, &constructor, "allSettled", 1, |i, _, a| combine(i, &arg(a, 0), Combine::AllSettled));
    method(interp, &constructor, "any", 1, |i, _, a| combine(i, &arg(a, 0), Combine::Any));
    method(interp, &constructor, "race", 1, |i, _, a| {
        let result = i.new_promise();
        let (resolve, reject) = i.resolvers(&result);
        for item in i.iterate(&arg(a, 0))? {
            let promise = i.promise_of(item);
            i.then(&promise, resolve.clone(), reject.clone());
        }
        Ok(Value::Object(result))
    });

    let global = interp.global.clone();
    method(interp, &global, "queueMicrotask", 1, |i, _, a| {
        let function = arg(a, 0);
        if !function.is_callable() {
            return i.throw("TypeError", "queueMicrotask needs a function");
        }
        i.queue.jobs.push_back(Job::Call { function, this: Value::Undefined, args: Vec::new() });
        Ok(Value::Undefined)
    });
    method(interp, &global, "setTimeout", 2, |i, _, a| add_timer(i, a, false));
    method(interp, &global, "setInterval", 2, |i, _, a| add_timer(i, a, true));
    method(interp, &global, "clearTimeout", 1, clear_timer);
    method(interp, &global, "clearInterval", 1, clear_timer);
}

/// What `Promise.any` rejects with when every promise did: an error
/// holding all their reasons.
fn aggregate_error(interp: &Interp, errors: Value) -> Value {
    let error = interp.error("Error", "All promises were rejected");
    if let Value::Object(e) = &error {
        e.define("name", Value::str("AggregateError"), false);
        e.define("errors", errors, false);
    }
    error
}

fn add_timer(interp: &mut Interp, args: &[Value], repeat: bool) -> Thrown<Value> {
    let callback = arg(args, 0);
    if !callback.is_callable() {
        return interp.throw("TypeError", "the callback must be a function");
    }
    let delay = interp.to_number(&arg(args, 1))?;
    let delay = if delay.is_nan() || delay < 0.0 { 0.0 } else { delay.min(2_147_483_647.0) };
    let id = interp.queue.next_timer;
    interp.queue.next_timer += 1;
    let due = interp.queue.time + delay;
    interp.queue.timers.push(Timer { id, due, callback, args: args.get(2..).map(<[Value]>::to_vec).unwrap_or_default(), every: repeat.then_some(delay) });
    Ok(Value::Number(id as f64))
}

fn clear_timer(interp: &mut Interp, _: &Value, args: &[Value]) -> Thrown<Value> {
    if let Value::Number(id) = arg(args, 0) {
        interp.queue.timers.retain(|t| t.id as f64 != id);
    }
    Ok(Value::Undefined)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Combine {
    All,
    AllSettled,
    Any,
}

fn combine(interp: &mut Interp, items: &Value, how: Combine) -> Thrown<Value> {
    let result = interp.new_promise();
    let items = interp.iterate(items)?;
    let values = interp.array(vec![Value::Undefined; items.len()]);
    let record = interp.object();
    record.define("left", Value::Number(items.len() as f64), true);
    record.define("values", values, true);
    if items.is_empty() {
        match how {
            Combine::Any => {
                let error = aggregate_error(interp, interp.array(Vec::new()));
                interp.settle(&result, error, true);
            }
            _ => {
                let empty = interp.array(Vec::new());
                interp.settle(&result, empty, false);
            }
        }
        return Ok(Value::Object(result));
    }
    // An item's outcome: data is [record, index, result promise, how,
    // whether it was rejected].
    let outcome: Captured = |i, d, _, a| {
        let (record, index, result) = (&d[0], &d[1], &d[2]);
        let how = d[3].clone();
        let rejected = matches!(d[4], Value::Bool(true));
        let Some(result) = Interp::as_promise(result) else { return Ok(Value::Undefined) };
        let is = |name: &str| matches!(&how, Value::String(s) if &**s == name);
        // all: a rejection rejects at once. any: a fulfilment fulfils at once.
        if (is("all") && rejected) || (is("any") && !rejected) {
            i.settle(&result, arg(a, 0), rejected);
            return Ok(Value::Undefined);
        }
        let entry = if is("allSettled") {
            let entry = i.object();
            entry.define("status", Value::str(if rejected { "rejected" } else { "fulfilled" }), true);
            entry.define(if rejected { "reason" } else { "value" }, arg(a, 0), true);
            Value::Object(entry)
        } else {
            arg(a, 0)
        };
        let values = i.get(record, "values")?;
        let key = i.to_key(index)?;
        i.put(&values, &key, entry)?;
        let left = i.get(record, "left")?;
        let left = i.to_number(&left)? - 1.0;
        i.put(record, "left", Value::Number(left))?;
        if left == 0.0 {
            if is("any") {
                let error = aggregate_error(i, values);
                i.settle(&result, error, true);
            } else {
                i.settle(&result, values, false);
            }
        }
        Ok(Value::Undefined)
    };
    let how_name = Value::str(match how {
        Combine::All => "all",
        Combine::AllSettled => "allSettled",
        Combine::Any => "any",
    });
    for (index, item) in items.into_iter().enumerate() {
        let promise = interp.promise_of(item);
        let data = |rejected: bool| vec![Value::Object(record.clone()), Value::Number(index as f64), Value::Object(result.clone()), how_name.clone(), Value::Bool(rejected)];
        let fulfilled = interp.captured("", 1, outcome, data(false));
        let rejected = interp.captured("", 1, outcome, data(true));
        interp.then(&promise, fulfilled, rejected);
    }
    Ok(Value::Object(result))
}

