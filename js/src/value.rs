//! Values: the primitive ones, and objects (plain ones, arrays, functions,
//! errors, maps and sets), with their properties and prototypes; and the
//! scopes variables live in.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Ref, RefCell, RefMut};

use crate::ast;
use crate::interp::Interp;

#[derive(Clone)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(Rc<str>),
    Object(Obj),
}

impl Value {
    pub fn str(text: &str) -> Value {
        Value::String(Rc::from(text))
    }

    pub fn string(text: String) -> Value {
        Value::String(Rc::from(text))
    }

    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }

    pub fn as_object(&self) -> Option<&Obj> {
        match self {
            Value::Object(object) => Some(object),
            _ => None,
        }
    }

    pub fn is_callable(&self) -> bool {
        self.as_object().is_some_and(|o| matches!(o.borrow().kind, Kind::Function(_)))
    }
}

impl core::fmt::Debug for Value {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Value::Undefined => write!(f, "undefined"),
            Value::Null => write!(f, "null"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::Number(n) => write!(f, "{}", crate::number::to_string(*n)),
            Value::String(s) => write!(f, "{s:?}"),
            Value::Object(_) => write!(f, "[object]"),
        }
    }
}

/// A reference to an object; objects are shared, and compared by identity.
#[derive(Clone)]
pub struct Obj(pub Rc<RefCell<Object>>);

impl Obj {
    pub fn new(proto: Option<Obj>, kind: Kind) -> Obj {
        Obj(Rc::new(RefCell::new(Object { props: Vec::new(), proto, kind, frozen: false })))
    }

    pub fn borrow(&self) -> Ref<'_, Object> {
        self.0.borrow()
    }

    pub fn borrow_mut(&self) -> RefMut<'_, Object> {
        self.0.borrow_mut()
    }

    pub fn same(&self, other: &Obj) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    /// Sets a property directly (no setters), as built-ins set themselves up.
    pub fn define(&self, key: &str, value: Value, enumerable: bool) {
        let mut object = self.borrow_mut();
        match object.props.iter_mut().find(|(k, _)| &**k == key) {
            Some((_, slot)) => *slot = Slot::Data { value, enumerable, writable: true },
            None => object.props.push((Rc::from(key), Slot::Data { value, enumerable, writable: true })),
        }
    }

    pub fn proto(&self) -> Option<Obj> {
        self.borrow().proto.clone()
    }
}

pub struct Object {
    /// In the order they were added (which is the order they're listed).
    pub props: Vec<(Rc<str>, Slot)>,
    pub proto: Option<Obj>,
    pub kind: Kind,
    /// `Object.freeze`d: its properties can't change.
    pub frozen: bool,
}

impl Object {
    pub fn own(&self, key: &str) -> Option<&Slot> {
        self.props.iter().find(|(k, _)| &**k == key).map(|(_, slot)| slot)
    }
}

pub enum Slot {
    Data { value: Value, enumerable: bool, writable: bool },
    Accessor { get: Option<Value>, set: Option<Value>, enumerable: bool },
}

impl Slot {
    pub fn enumerable(&self) -> bool {
        match self {
            Slot::Data { enumerable, .. } | Slot::Accessor { enumerable, .. } => *enumerable,
        }
    }
}

pub enum Kind {
    Plain,
    Array(Vec<Value>),
    Function(Func),
    /// An error (its message and name are ordinary properties).
    Error,
    /// A String, Number or Boolean object around a primitive.
    Boxed(Value),
    /// Keys and values, in the order they were set.
    Map(Vec<(Value, Value)>),
    Set(Vec<Value>),
    /// Milliseconds since 1970.
    Date(f64),
    RegExp(Rc<crate::regex::Regex>),
    Promise(PromiseState),
    /// Something of the host program's (a web page's element, say): which
    /// one, by the host's own numbering.
    Host(usize),
}

/// Where a promise has got to: waiting (with what to do when it settles),
/// or settled.
pub enum PromiseState {
    Pending(Vec<Reaction>),
    Fulfilled(Value),
    Rejected(Value),
}

/// What `then` asked for: handlers for each outcome, and the promise it
/// gave back, which their result settles.
pub struct Reaction {
    pub fulfilled: Value,
    pub rejected: Value,
    pub next: Obj,
}

/// A native function with values of its own (a promise's resolve, say).
pub type Captured = fn(&mut Interp, &[Value], &Value, &[Value]) -> Result<Value, Value>;

pub type Native = fn(&mut Interp, &Value, &[Value]) -> Result<Value, Value>;

pub enum Func {
    /// One the script wrote. `this` is set for arrow functions (they take
    /// the `this` where they were made); `home` is the object a method
    /// belongs to, for `super`.
    Script { def: Rc<ast::Function>, scope: Scope, this: Option<Value>, home: Option<Obj> },
    /// A class: its definition, the scope it was made in, the class it
    /// extends, and its prototype.
    Class { def: Rc<ast::Class>, scope: Scope, parent: Option<Obj>, prototype: Obj },
    Native(Native),
    Captured { f: Captured, data: Vec<Value> },
    /// `f.bind(this, ...args)`.
    Bound { target: Obj, this: Value, args: Vec<Value> },
}

/// Where variables live: names and values, and the scope around it.
pub type Scope = Rc<RefCell<ScopeData>>;

pub struct ScopeData {
    /// Name, value, and whether it's a `const`.
    pub vars: Vec<(Rc<str>, Value, bool)>,
    pub parent: Option<Scope>,
}

pub fn new_scope(parent: Option<&Scope>) -> Scope {
    Rc::new(RefCell::new(ScopeData { vars: Vec::new(), parent: parent.cloned() }))
}

/// Whether `key` is an array index ("0", "1", ...), and which.
pub fn index_of(key: &str) -> Option<usize> {
    if key.is_empty() || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.parse::<u32>().ok().filter(|&n| n != u32::MAX).map(|n| n as usize)
}
