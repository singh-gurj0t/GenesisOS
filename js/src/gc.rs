//! The cycle collector. Objects are reference counted, so most garbage is
//! freed the moment nothing refers to it; what refers to itself in a ring
//! (a closure kept in an object its own scope holds, two objects pointing
//! at each other) never reaches zero. Now and then this finds such rings,
//! the way CPython does:
//!
//! 1. For each object and environment the engine made, take its reference
//!    count, then subtract the references other such objects hold to it.
//!    What's left over is held from outside (the VM's registers, the host,
//!    the engine's own fields): those are the roots.
//! 2. Mark everything reachable from the roots.
//! 3. The rest is garbage nothing outside can reach: empty it, which
//!    breaks the rings, and reference counting frees it.
//!
//! Anything the collector can't look inside (an object borrowed at the
//! time, one the host made itself) counts as held from outside, so the
//! collector can only miss garbage, never free what's still used.

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell, UnsafeCell};

use crate::interp::Interp;
use crate::value::*;

/// Collect after this many new objects at least.
const MIN_THRESHOLD: usize = 100_000;

/// What a collector tracks: a slot for each object and environment (the
/// low bit of an environment's pointer is set). Each takes itself out as
/// it's freed, so its memory goes back at once; free slots are reused.
#[derive(Default)]
pub struct Tracked {
    slots: UnsafeCell<Vec<*const ()>>,
    free: UnsafeCell<Vec<u32>>,
}

impl Tracked {
    #[inline]
    fn add(&self, p: *const ()) -> u32 {
        // SAFETY: one thread, and no reference into the lists outlives a
        // call (the collector copies what it needs first).
        unsafe {
            let slots = &mut *self.slots.get();
            match (*self.free.get()).pop() {
                Some(at) => {
                    slots[at as usize] = p;
                    at
                }
                None => {
                    slots.push(p);
                    (slots.len() - 1) as u32
                }
            }
        }
    }

    #[inline]
    pub(crate) fn remove(&self, at: u32) {
        // SAFETY: as in `add`.
        unsafe {
            if let Some(slot) = (&mut *self.slots.get()).get_mut(at as usize) {
                *slot = core::ptr::null();
                (*self.free.get()).push(at);
            }
        }
    }

    fn live(&self) -> usize {
        unsafe { (&*self.slots.get()).len() - (&*self.free.get()).len() }
    }
}

pub struct Collector {
    tracked: Rc<Tracked>,
    pub pending: Cell<bool>,
    since: Cell<usize>,
    threshold: Cell<usize>,
    epoch: Cell<u32>,
    /// Collections run, and what the last one freed (for tests and the
    /// curious).
    pub runs: Cell<u32>,
    pub freed: Cell<usize>,
}

impl Default for Collector {
    fn default() -> Self {
        Collector::new()
    }
}

impl Collector {
    pub fn new() -> Collector {
        Collector {
            tracked: Rc::new(Tracked::default()),
            pending: Cell::new(false),
            since: Cell::new(0),
            threshold: Cell::new(MIN_THRESHOLD),
            epoch: Cell::new(0),
            runs: Cell::new(0),
            freed: Cell::new(0),
        }
    }

    #[inline]
    fn bump(&self) {
        let since = self.since.get() + 1;
        self.since.set(since);
        if since >= self.threshold.get() {
            self.pending.set(true);
        }
    }

    #[inline]
    pub fn track(&self, o: &Obj) {
        if let Ok(b) = o.0.try_borrow() {
            self.note(&b.gc, Rc::as_ptr(&o.0) as *const ());
        }
    }

    #[inline]
    pub fn track_env(&self, e: &Env) {
        self.note(&e.gc, (Rc::as_ptr(e) as usize | 1) as *const ());
    }

    #[inline]
    fn note(&self, gc: &GcCell, p: *const ()) {
        if let Some(old) = gc.list.take() {
            // Tracked already.
            gc.list.set(Some(old));
            return;
        }
        gc.slot.set(self.tracked.add(p));
        gc.list.set(Some(self.tracked.clone()));
        self.bump();
    }
}

/// Something the collector looks inside.
#[derive(Clone)]
enum Node {
    Obj(Obj),
    Env(Env),
}

fn gc_of(node: &Node) -> Option<(u32, i32)> {
    match node {
        Node::Obj(o) => o.0.try_borrow().ok().map(|b| (b.gc.mark.get(), b.gc.refs.get())),
        Node::Env(e) => Some((e.gc.mark.get(), e.gc.refs.get())),
    }
}

fn push(out: &mut Vec<Node>, v: &Value) {
    if let Value::Object(o) = v {
        out.push(Node::Obj(o.clone()));
    }
}

/// The objects and environments a node refers to.
fn children(node: &Node, out: &mut Vec<Node>) -> bool {
    match node {
        Node::Env(e) => {
            e.each(|v| push(out, v));
            if let Some(p) = &e.parent {
                out.push(Node::Env(p.clone()));
            }
            true
        }
        Node::Obj(o) => {
            let Ok(b) = o.0.try_borrow() else { return false };
            b.props.values(|v| push(out, v));
            if let Some(p) = &b.proto {
                out.push(Node::Obj(p.clone()));
            }
            if let Some(extra) = &b.extra {
                for (_, v) in &extra.weak_values {
                    push(out, v);
                }
            }
            match &b.kind {
                Kind::Array(items) | Kind::Arguments(items) => items.iter().for_each(|v| push(out, v)),
                Kind::Boxed(v) => push(out, v),
                Kind::Accessor(a, c) => {
                    push(out, a);
                    push(out, c);
                }
                Kind::Map(m) | Kind::Set(m) => {
                    for (k, v) in m.entries.iter().flatten() {
                        push(out, k);
                        push(out, v);
                    }
                }
                Kind::Promise(state) => match state {
                    PromiseState::Pending(reactions) => {
                        for r in reactions {
                            push(out, &r.fulfilled);
                            push(out, &r.rejected);
                            if let Some(n) = &r.next {
                                out.push(Node::Obj(n.clone()));
                            }
                        }
                    }
                    PromiseState::Fulfilled(v) | PromiseState::Rejected(v) => push(out, v),
                },
                Kind::Function(f) => match f {
                    Func::Script(c) => {
                        if let Some(env) = &c.env {
                            out.push(Node::Env(env.clone()));
                        }
                        if let Some(t) = &c.this {
                            push(out, t);
                        }
                        if let Some(e) = &c.extra {
                            if let Some(v) = &e.new_target {
                                push(out, v);
                            }
                            for o in [&e.home, &e.fields].into_iter().flatten() {
                                out.push(Node::Obj(o.clone()));
                            }
                        }
                    }
                    Func::Captured { data, .. } => data.iter().for_each(|v| push(out, v)),
                    Func::Bound(bound) => {
                        out.push(Node::Obj(bound.target.clone()));
                        push(out, &bound.this);
                        bound.args.iter().for_each(|v| push(out, v));
                    }
                    Func::Native(_) => {}
                },
                Kind::Proxy(Some(p)) => {
                    out.push(Node::Obj(p.target.clone()));
                    out.push(Node::Obj(p.handler.clone()));
                }
                Kind::Generator(g) => {
                    let mut values = Vec::new();
                    let mut envs = Vec::new();
                    g.each(|v| values.push(v.clone()), |e| envs.push(e.clone()));
                    for v in &values {
                        push(out, v);
                    }
                    out.extend(envs.into_iter().map(Node::Env));
                }
                Kind::Typed(t) => out.push(Node::Obj(t.buffer.clone())),
                Kind::Iter(it) => push(out, &it.target),
                Kind::ForIn(f) => out.push(Node::Obj(f.object.clone())),
                Kind::FinalizationRegistry(f) => {
                    push(out, &f.callback);
                    for (_, held, token) in &f.cells {
                        push(out, held);
                        push(out, token);
                    }
                }
                _ => {}
            }
            true
        }
    }
}

impl Interp {
    /// Notes a new object for the collector.
    #[inline]
    pub(crate) fn gc_track(&self, o: &Obj) {
        self.gc.track(o);
    }

    /// Finds and frees garbage in rings. Returns how many objects and
    /// environments it freed.
    pub fn collect_garbage(&mut self) -> usize {
        let gc = &self.gc;
        gc.pending.set(false);
        gc.since.set(0);
        gc.runs.set(gc.runs.get() + 1);
        let epoch = gc.epoch.get().wrapping_add(2) | 2;
        gc.epoch.set(epoch);
        let tracked = epoch;
        let alive = epoch + 1;
        // Everything still alive, held for the length of the collection.
        let mut nodes: Vec<Node> = Vec::new();
        // SAFETY: each slot holds a live object or environment (it leaves
        // as it's freed), and nothing is freed or tracked during the loop.
        unsafe {
            let slots = &*gc.tracked.slots.get();
            nodes.reserve(slots.len());
            for &p in slots {
                if p.is_null() {
                    continue;
                }
                if p as usize & 1 == 0 {
                    let p = p as *const RefCell<Object>;
                    Rc::increment_strong_count(p);
                    nodes.push(Node::Obj(Obj(Rc::from_raw(p))));
                } else {
                    let p = (p as usize & !1) as *const EnvData;
                    Rc::increment_strong_count(p);
                    nodes.push(Node::Env(Rc::from_raw(p)));
                }
            }
        }
        // 1. Counts, less what other tracked nodes hold.
        for n in &nodes {
            match n {
                Node::Obj(o) => {
                    let count = Rc::strong_count(&o.0) as i32 - 1;
                    if let Ok(b) = o.0.try_borrow() {
                        b.gc.mark.set(tracked);
                        b.gc.refs.set(count);
                    }
                }
                Node::Env(e) => {
                    e.gc.mark.set(tracked);
                    e.gc.refs.set(Rc::strong_count(e) as i32 - 1);
                }
            }
        }
        let mut kids = Vec::new();
        let mut unreadable: Vec<Node> = Vec::new();
        for n in &nodes {
            kids.clear();
            if !children(n, &mut kids) {
                unreadable.push(n.clone());
                continue;
            }
            for k in &kids {
                match k {
                    Node::Obj(o) => {
                        if let Ok(b) = o.0.try_borrow()
                            && b.gc.mark.get() == tracked
                        {
                            b.gc.refs.set(b.gc.refs.get() - 1);
                        }
                    }
                    Node::Env(e) => {
                        if e.gc.mark.get() == tracked {
                            e.gc.refs.set(e.gc.refs.get() - 1);
                        }
                    }
                }
            }
        }
        // 2. Mark what the roots reach.
        let mut work: Vec<Node> = Vec::new();
        for n in nodes.iter().chain(unreadable.iter()) {
            let root = match gc_of(n) {
                Some((mark, refs)) => mark == tracked && refs > 0,
                None => true,
            };
            if root {
                set_mark(n, alive);
                work.push(n.clone());
            }
        }
        while let Some(n) = work.pop() {
            kids.clear();
            children(&n, &mut kids);
            for k in kids.drain(..) {
                if let Some((mark, _)) = gc_of(&k)
                    && mark == tracked
                {
                    set_mark(&k, alive);
                    work.push(k);
                }
            }
        }
        // 3. Empty the garbage.
        let mut taken = Pending::new();
        let mut freed = 0;
        for n in &nodes {
            let Some((mark, _)) = gc_of(n) else { continue };
            if mark != tracked {
                continue;
            }
            freed += 1;
            match n {
                Node::Obj(o) => {
                    if let Ok(mut b) = o.0.try_borrow_mut() {
                        b.take_children(&mut taken);
                    }
                }
                Node::Env(e) => {
                    taken.extend(e.clear().into_iter().map(Owned::Value));
                }
            }
        }
        drop(nodes);
        drop(unreadable);
        taken.drain();
        // Finalizers whose targets are gone.
        crate::builtins::collections::run_finalizers(self);
        let live = self.gc.tracked.live();
        self.gc.threshold.set((live * 2).max(MIN_THRESHOLD));
        self.gc.freed.set(freed);
        freed
    }
}

fn set_mark(n: &Node, mark: u32) {
    match n {
        Node::Obj(o) => {
            if let Ok(b) = o.0.try_borrow() {
                b.gc.mark.set(mark);
            }
        }
        Node::Env(e) => e.gc.mark.set(mark),
    }
}
