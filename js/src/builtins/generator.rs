//! Generator objects (`next`, `return`, `throw`), async generators (each
//! request queued, answered with a promise), and the wrapper that lets
//! `for await` and `yield*` in async generators read sync iterators.

use alloc::vec;

use super::{arg, method};
use crate::interp::{Interp, Thrown};
use crate::shape;
use crate::value::*;
use crate::vm::{AsyncGenRequest, Exit, GenKind, GenState, Resume};

fn this_generator(interp: &Interp, this: &Value, kind: GenKind) -> Thrown<Obj> {
    if let Value::Object(o) = this
        && let Kind::Generator(g) = &o.borrow().kind
        && g.kind == kind
    {
        return Ok(o.clone());
    }
    interp.type_error("next method called on incompatible receiver")
}

/// An async generator request: queue it, and run if idle.
fn enqueue(interp: &mut Interp, this: &Value, mode: Resume, value: Value) -> Thrown<Value> {
    let promise = interp.new_promise();
    let gen_obj = match this_generator(interp, this, GenKind::AsyncGenerator) {
        Ok(g) => g,
        Err(e) => {
            interp.settle(&promise, e, true);
            return Ok(Value::Object(promise));
        }
    };
    let idle = {
        let mut b = gen_obj.borrow_mut();
        let Kind::Generator(g) = &mut b.kind else { unreachable!() };
        g.queue.push_back(AsyncGenRequest { mode, value, promise: promise.clone() });
        g.queue.len() == 1 && g.state != GenState::Running && g.state != GenState::AwaitingReturn
    };
    if idle {
        drain(interp, &gen_obj);
    }
    Ok(Value::Object(promise))
}

/// Answers queued requests while the generator can (it runs until it
/// yields, returns, throws or awaits).
fn drain(interp: &mut Interp, gen_obj: &Obj) {
    loop {
        let (state, head) = {
            let b = gen_obj.borrow();
            let Kind::Generator(g) = &b.kind else { return };
            (g.state, g.queue.front().map(|r| (r.mode, r.value.clone())))
        };
        let Some((mode, value)) = head else { return };
        if state == GenState::Running || state == GenState::AwaitingReturn {
            return;
        }
        if state == GenState::Completed || (state == GenState::SuspendedStart && mode != Resume::Next) {
            if let Kind::Generator(g) = &mut gen_obj.borrow_mut().kind {
                g.state = GenState::Completed;
                g.saved = None;
            }
            match mode {
                Resume::Next => {
                    let r = interp.iter_result(value_or_undefined(), true);
                    answer(interp, gen_obj, Ok(r));
                }
                Resume::Throw => answer(interp, gen_obj, Err(value)),
                Resume::Return => {
                    // Awaits the value first.
                    if let Kind::Generator(g) = &mut gen_obj.borrow_mut().kind {
                        g.state = GenState::AwaitingReturn;
                    }
                    await_return(interp, gen_obj, value);
                    return;
                }
            }
            continue;
        }
        let Some(result) = interp.run_async_gen(gen_obj, mode, value) else { return };
        async_gen_after(interp, gen_obj, result);
        return;
    }
}

fn value_or_undefined() -> Value {
    Value::Undefined
}

/// Settles the oldest request's promise.
fn answer(interp: &mut Interp, gen_obj: &Obj, result: Thrown<Value>) {
    let request = match &mut gen_obj.borrow_mut().kind {
        Kind::Generator(g) => g.queue.pop_front(),
        _ => None,
    };
    if let Some(r) = request {
        match result {
            Ok(v) => interp.resolve_promise(&r.promise, v),
            Err(e) => interp.settle(&r.promise, e, true),
        }
    }
}

fn await_return(interp: &mut Interp, gen_obj: &Obj, value: Value) {
    let p = interp.promise_of(value);
    let data = vec![Value::Object(gen_obj.clone())];
    let ok: Captured = |i, d, _, a| {
        if let Value::Object(g) = &d[0] {
            if let Kind::Generator(gd) = &mut g.borrow_mut().kind {
                gd.state = GenState::Completed;
            }
            let r = i.iter_result(arg(a, 0), true);
            answer(i, g, Ok(r));
            drain(i, g);
        }
        Ok(Value::Undefined)
    };
    let err: Captured = |i, d, _, a| {
        if let Value::Object(g) = &d[0] {
            if let Kind::Generator(gd) = &mut g.borrow_mut().kind {
                gd.state = GenState::Completed;
            }
            answer(i, g, Err(arg(a, 0)));
            drain(i, g);
        }
        Ok(Value::Undefined)
    };
    let f = interp.captured("", 1, ok, data.clone());
    let r = interp.captured("", 1, err, data);
    interp.then_internal(&p, f, r);
}

/// After an async generator ran: answer a request, or wait for an await.
pub fn async_gen_after(interp: &mut Interp, gen_obj: &Obj, result: Thrown<Exit>) {
    match result {
        Ok(Exit::Await(v)) => {
            let saved = interp.detach_frame();
            if let Kind::Generator(g) = &mut gen_obj.borrow_mut().kind {
                g.saved = Some(saved);
                g.state = GenState::Running;
            }
            interp.await_then(gen_obj, v);
        }
        Ok(Exit::Yield(v)) => {
            let saved = interp.detach_frame();
            if let Kind::Generator(g) = &mut gen_obj.borrow_mut().kind {
                g.saved = Some(saved);
                g.state = GenState::SuspendedYield;
            }
            let r = interp.iter_result(v, false);
            answer(interp, gen_obj, Ok(r));
            drain(interp, gen_obj);
        }
        Ok(Exit::Return(v)) => {
            if let Kind::Generator(g) = &mut gen_obj.borrow_mut().kind {
                g.state = GenState::Completed;
                g.saved = None;
            }
            let r = interp.iter_result(v, true);
            answer(interp, gen_obj, Ok(r));
            drain(interp, gen_obj);
        }
        Ok(Exit::Start) => {}
        Err(e) => {
            if let Kind::Generator(g) = &mut gen_obj.borrow_mut().kind {
                g.state = GenState::Completed;
                g.saved = None;
            }
            if matches!(&e, Value::Symbol(s) if s.same(&interp.intrinsics.return_signal)) {
                let v = interp.pending_return.take().unwrap_or(Value::Undefined);
                let r = interp.iter_result(v, true);
                answer(interp, gen_obj, Ok(r));
            } else {
                answer(interp, gen_obj, Err(e));
            }
            drain(interp, gen_obj);
        }
    }
}

pub fn install(interp: &mut Interp) {
    let proto = interp.protos.generator.clone();
    method(interp, &proto, "next", 1, |i, this, a| {
        let gen_obj = this_generator(i, this, GenKind::Generator)?;
        i.resume_generator(&gen_obj, Resume::Next, arg(a, 0))
    });
    method(interp, &proto, "return", 1, |i, this, a| {
        let gen_obj = this_generator(i, this, GenKind::Generator)?;
        i.resume_generator(&gen_obj, Resume::Return, arg(a, 0))
    });
    method(interp, &proto, "throw", 1, |i, this, a| {
        let gen_obj = this_generator(i, this, GenKind::Generator)?;
        i.resume_generator(&gen_obj, Resume::Throw, arg(a, 0))
    });
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("Generator"), shape::CONFIGURABLE);

    let proto = interp.protos.async_generator.clone();
    method(interp, &proto, "next", 1, |i, this, a| enqueue(i, this, Resume::Next, arg(a, 0)));
    method(interp, &proto, "return", 1, |i, this, a| enqueue(i, this, Resume::Return, arg(a, 0)));
    method(interp, &proto, "throw", 1, |i, this, a| enqueue(i, this, Resume::Throw, arg(a, 0)));
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("AsyncGenerator"), shape::CONFIGURABLE);
}
