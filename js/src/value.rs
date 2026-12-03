//! Values: the primitive ones (numbers, strings, symbols, BigInts...) and
//! objects, with their properties (kept by shape, see [`crate::shape`], or
//! in a dictionary), prototypes and kinds (arrays, functions, maps, typed
//! arrays, promises, generators...); and the environments closures keep
//! their variables in.
//!
//! Objects are shared (`Rc`), so most garbage goes as soon as nothing
//! refers to it; what refers to itself in a ring is found and broken up by
//! the cycle collector ([`crate::gc`]).

use alloc::boxed::Box;
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, Ref, RefCell, RefMut, UnsafeCell};
use core::sync::atomic::{AtomicU32, Ordering};

use crate::bigint::BigInt;
use crate::hashindex::HashIndex;
use crate::interp::Interp;
use crate::shape::{self, Shape};
pub use crate::string::JsStr;

#[derive(Clone)]
pub enum Value {
    Undefined,
    Null,
    Bool(bool),
    Number(f64),
    String(JsStr),
    Symbol(Sym),
    BigInt(Rc<BigInt>),
    Object(Obj),
}

impl Value {
    /// Whether it refers to something kept elsewhere (and counted).
    #[inline(always)]
    pub fn is_heap(&self) -> bool {
        !matches!(self, Value::Undefined | Value::Null | Value::Bool(_) | Value::Number(_))
    }

    pub fn str(text: &str) -> Value {
        Value::String(JsStr::new(text))
    }

    pub fn string(text: String) -> Value {
        Value::String(JsStr::from_string(text))
    }

    pub fn is_nullish(&self) -> bool {
        matches!(self, Value::Undefined | Value::Null)
    }

    pub fn is_undefined(&self) -> bool {
        matches!(self, Value::Undefined)
    }

    pub fn as_object(&self) -> Option<&Obj> {
        match self {
            Value::Object(object) => Some(object),
            _ => None,
        }
    }

    pub fn is_object(&self) -> bool {
        matches!(self, Value::Object(_))
    }

    pub fn is_callable(&self) -> bool {
        self.as_object().is_some_and(Obj::is_callable)
    }

    pub fn as_number(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            _ => None,
        }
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
            Value::Symbol(s) => write!(f, "Symbol({})", s.description().map(|d| d.as_str()).unwrap_or("")),
            Value::BigInt(b) => write!(f, "{}n", b.to_string_radix(10)),
            Value::Object(_) => write!(f, "[object]"),
        }
    }
}

impl From<f64> for Value {
    fn from(n: f64) -> Value {
        Value::Number(n)
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}

impl From<JsStr> for Value {
    fn from(s: JsStr) -> Value {
        Value::String(s)
    }
}

impl From<Obj> for Value {
    fn from(o: Obj) -> Value {
        Value::Object(o)
    }
}

// Symbols.

/// Symbols 1 to 99 are the well-known ones (`Symbol.iterator`...), the
/// same in every engine (compared by number).
static NEXT_SYMBOL: AtomicU32 = AtomicU32::new(100);

#[derive(Clone)]
pub struct Sym(pub Rc<SymData>);

pub struct SymData {
    pub description: Option<JsStr>,
    pub id: u32,
    /// A class's `#private` name: never listed, never seen by proxies.
    pub private: bool,
    /// Made by `Symbol.for`.
    pub registered: bool,
}

impl Sym {
    pub fn new(description: Option<JsStr>) -> Sym {
        Sym(Rc::new(SymData { description, id: NEXT_SYMBOL.fetch_add(1, Ordering::Relaxed), private: false, registered: false }))
    }

    /// A symbol with a fixed number (the well-known ones).
    pub fn with_id(id: u32, description: &str) -> Sym {
        Sym(Rc::new(SymData { description: Some(JsStr::new(description)), id, private: false, registered: false }))
    }

    pub fn private(name: JsStr) -> Sym {
        Sym(Rc::new(SymData { description: Some(name), id: NEXT_SYMBOL.fetch_add(1, Ordering::Relaxed), private: true, registered: false }))
    }

    pub fn registered(key: JsStr) -> Sym {
        Sym(Rc::new(SymData { description: Some(key), id: NEXT_SYMBOL.fetch_add(1, Ordering::Relaxed), private: false, registered: true }))
    }

    pub fn description(&self) -> Option<&JsStr> {
        self.0.description.as_ref()
    }

    pub fn same(&self, other: &Sym) -> bool {
        self.0.id == other.0.id
    }

    pub fn id(&self) -> u32 {
        self.0.id
    }

    pub fn is_private(&self) -> bool {
        self.0.private
    }
}

// Property keys.

/// A property's key: an array index, a string, or a symbol. Strings that
/// are array indexes ("0", "42") are always kept as `Index`.
#[derive(Clone)]
pub enum PropKey {
    Index(u32),
    Str(JsStr),
    Sym(Sym),
}

impl PropKey {
    /// The key for a string ("3" is index 3).
    pub fn from_str(text: &str) -> PropKey {
        match index_of(text) {
            Some(i) => PropKey::Index(i as u32),
            None => PropKey::Str(JsStr::new(text)),
        }
    }

    pub fn from_js(text: &JsStr) -> PropKey {
        let bytes = text.as_str().as_bytes();
        if !bytes.is_empty() && bytes.len() <= 10 && bytes[0].is_ascii_digit()
            && let Some(i) = index_of(text)
        {
            return PropKey::Index(i as u32);
        }
        PropKey::Str(text.clone())
    }

    pub fn hash(&self) -> u32 {
        match self {
            PropKey::Index(i) => i.wrapping_mul(0x9E37_79B9) | 1,
            PropKey::Str(s) => s.hash(),
            PropKey::Sym(s) => s.0.id.wrapping_mul(0x85EB_CA6B) ^ 0x5555,
        }
    }

    pub fn is_symbol(&self) -> bool {
        matches!(self, PropKey::Sym(_))
    }

    pub fn is_private(&self) -> bool {
        matches!(self, PropKey::Sym(s) if s.is_private())
    }

    /// The key as a value (`Object.keys`, `Reflect.ownKeys`).
    pub fn to_value(&self) -> Value {
        match self {
            PropKey::Index(i) => Value::String(JsStr::from_string(crate::number::to_string(*i as f64))),
            PropKey::Str(s) => Value::String(s.clone()),
            PropKey::Sym(s) => Value::Symbol(s.clone()),
        }
    }

    /// For messages: "name", "3", "Symbol(x)".
    pub fn display(&self) -> String {
        match self {
            PropKey::Index(i) => alloc::format!("{i}"),
            PropKey::Str(s) => String::from(s.as_str()),
            PropKey::Sym(s) => alloc::format!("Symbol({})", s.description().map(|d| d.as_str()).unwrap_or("")),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            PropKey::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }
}

impl PartialEq for PropKey {
    fn eq(&self, other: &PropKey) -> bool {
        match (self, other) {
            (PropKey::Index(a), PropKey::Index(b)) => a == b,
            (PropKey::Str(a), PropKey::Str(b)) => a == b,
            (PropKey::Sym(a), PropKey::Sym(b)) => a.same(b),
            _ => false,
        }
    }
}

impl Eq for PropKey {}

/// Whether `key` is an array index ("0", "1", ...), and which.
pub fn index_of(key: &str) -> Option<usize> {
    if key.is_empty() || key.len() > 10 || (key.len() > 1 && key.starts_with('0')) || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    key.parse::<u32>().ok().filter(|&n| n != u32::MAX).map(|n| n as usize)
}

// Properties.

/// What scripts and the host see of one property.
#[derive(Clone)]
pub enum Slot {
    Data { value: Value, enumerable: bool, writable: bool, configurable: bool },
    Accessor { get: Option<Value>, set: Option<Value>, enumerable: bool, configurable: bool },
}

impl Slot {
    pub fn enumerable(&self) -> bool {
        match self {
            Slot::Data { enumerable, .. } | Slot::Accessor { enumerable, .. } => *enumerable,
        }
    }
}

pub struct DictEntry {
    pub key: PropKey,
    pub value: Value,
    pub flags: u8,
}

/// An object's own properties: by shape (values only, the shape says
/// which is which) or, for objects whose properties come and go, in a
/// dictionary.
pub enum Props {
    Shaped { shape: Rc<Shape>, values: Slots },
    Dict(Box<Dict>),
}

#[derive(Default)]
pub struct Dict {
    pub entries: Vec<Option<DictEntry>>,
    index: HashIndex,
    live: usize,
}

/// Objects with more properties than this keep them in a dictionary.
const MAX_SHAPED: usize = 128;

impl Dict {
    fn find(&self, key: &PropKey) -> Option<usize> {
        self.index.find(key.hash(), |at| self.entries[at as usize].as_ref().is_some_and(|e| e.key == *key)).map(|at| at as usize)
    }

    fn find_str(&self, key: &str) -> Option<usize> {
        self.index
            .find(crate::string::hash_str(key), |at| self.entries[at as usize].as_ref().is_some_and(|e| matches!(&e.key, PropKey::Str(s) if s.as_str() == key)))
            .map(|at| at as usize)
    }

    fn push(&mut self, key: PropKey, value: Value, flags: u8) -> usize {
        let at = self.entries.len();
        self.index.insert(key.hash(), at as u32);
        self.entries.push(Some(DictEntry { key, value, flags }));
        self.live += 1;
        at
    }

    fn remove(&mut self, at: usize) {
        if let Some(e) = self.entries[at].take() {
            self.index.remove(e.key.hash(), at as u32);
            self.live -= 1;
        }
        if self.entries.len() > 16 && self.live * 2 < self.entries.len() {
            self.compact();
        }
    }

    fn compact(&mut self) {
        let old = core::mem::take(&mut self.entries);
        self.index.clear();
        self.live = 0;
        for e in old.into_iter().flatten() {
            self.push(e.key, e.value, e.flags);
        }
    }
}

impl Props {
    pub fn new(shape: Rc<Shape>) -> Props {
        Props::Shaped { shape, values: Slots::default() }
    }

    pub fn len(&self) -> usize {
        match self {
            Props::Shaped { values, .. } => values.len(),
            Props::Dict(d) => d.live,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The shape's id, if the properties are kept by shape (for caches).
    #[inline]
    pub fn shape_id(&self) -> u64 {
        match self {
            Props::Shaped { shape, .. } => shape.id,
            Props::Dict(_) => 0,
        }
    }

    /// Where `key` is, and its attributes.
    #[inline]
    pub fn find(&self, key: &PropKey) -> Option<(usize, u8)> {
        match self {
            Props::Shaped { shape, .. } => shape.find(key),
            Props::Dict(d) => d.find(key).map(|at| (at, d.entries[at].as_ref().map_or(0, |e| e.flags))),
        }
    }

    pub fn find_str(&self, key: &str) -> Option<(usize, u8)> {
        match self {
            Props::Shaped { shape, .. } => shape.find_str(key),
            Props::Dict(d) => d.find_str(key).map(|at| (at, d.entries[at].as_ref().map_or(0, |e| e.flags))),
        }
    }

    #[inline]
    pub fn value(&self, slot: usize) -> &Value {
        match self {
            Props::Shaped { values, .. } => &values[slot],
            Props::Dict(d) => &d.entries[slot].as_ref().unwrap().value,
        }
    }

    #[inline]
    pub fn value_mut(&mut self, slot: usize) -> &mut Value {
        match self {
            Props::Shaped { values, .. } => &mut values[slot],
            Props::Dict(d) => &mut d.entries[slot].as_mut().unwrap().value,
        }
    }

    /// Adds a property that isn't there yet; returns its slot.
    pub fn add(&mut self, key: PropKey, value: Value, flags: u8, shaped_only: bool) -> usize {
        match self {
            Props::Shaped { shape, values } => {
                if values.len() >= MAX_SHAPED && !shaped_only {
                    self.to_dict();
                    return self.add(key, value, flags, shaped_only);
                }
                *shape = shape.add(key, flags);
                values.push(value);
                debug_assert_eq!(shape.len(), values.len(), "define");
                values.len() - 1
            }
            Props::Dict(d) => d.push(key, value, flags),
        }
    }

    pub fn remove(&mut self, key: &PropKey) -> bool {
        self.to_dict();
        let Props::Dict(d) = self else { return false };
        match d.find(key) {
            Some(at) => {
                d.remove(at);
                true
            }
            None => false,
        }
    }

    /// Changes a property's attributes; returns its slot (unchanged).
    pub fn set_flags(&mut self, slot: usize, flags: u8) -> usize {
        match self {
            Props::Shaped { shape, values } => {
                // A new chain of shapes with the one entry changed (rare:
                // prototypes being set up, frozen properties...).
                let mut fresh = Shape::root();
                for i in 0..values.len() {
                    let e = shape.entry(i);
                    fresh = fresh.add(e.key.clone(), if i == slot { flags } else { e.flags });
                }
                *shape = fresh;
                slot
            }
            Props::Dict(d) => {
                if let Some(e) = d.entries[slot].as_mut() {
                    e.flags = flags;
                }
                slot
            }
        }
    }

    pub fn key(&self, slot: usize) -> PropKey {
        match self {
            Props::Shaped { shape, .. } => shape.entry(slot).key.clone(),
            Props::Dict(d) => d.entries[slot].as_ref().unwrap().key.clone(),
        }
    }

    pub fn is_dict(&self) -> bool {
        matches!(self, Props::Dict(_))
    }

    /// Leaves shapes for a dictionary of its own.
    pub fn to_dict(&mut self) {
        let Props::Shaped { shape, values } = self else { return };
        let mut dict = Dict::default();
        for (i, value) in core::mem::take(values).into_vec().into_iter().enumerate() {
            let e = shape.entry(i);
            dict.push(e.key.clone(), value, e.flags);
        }
        *self = Props::Dict(Box::new(dict));
    }

    /// Each property, in the order added: key, attributes, value.
    pub fn each(&self, mut visit: impl FnMut(&PropKey, u8, &Value)) {
        match self {
            Props::Shaped { shape, values } => {
                for (i, value) in values.iter().enumerate() {
                    let e = shape.entry(i);
                    visit(&e.key, e.flags, value);
                }
            }
            Props::Dict(d) => {
                for e in d.entries.iter().flatten() {
                    visit(&e.key, e.flags, &e.value);
                }
            }
        }
    }

    /// The named (string-keyed) properties, as the host sees them.
    pub fn iter(&self) -> impl Iterator<Item = (&JsStr, Slot)> + '_ {
        let mut list: Vec<(&JsStr, Slot)> = Vec::new();
        match self {
            Props::Shaped { shape, values } => {
                for (i, value) in values.iter().enumerate() {
                    let e = shape.entry(i);
                    if let PropKey::Str(s) = &e.key {
                        list.push((s, slot_of(e.flags, value)));
                    }
                }
            }
            Props::Dict(d) => {
                for e in d.entries.iter().flatten() {
                    if let PropKey::Str(s) = &e.key {
                        list.push((s, slot_of(e.flags, &e.value)));
                    }
                }
            }
        }
        list.into_iter()
    }

    /// Every value (for the collector).
    pub(crate) fn values(&self, mut visit: impl FnMut(&Value)) {
        match self {
            Props::Shaped { values, .. } => values.iter().for_each(&mut visit),
            Props::Dict(d) => d.entries.iter().flatten().for_each(|e| visit(&e.value)),
        }
    }

    pub(crate) fn take_values(&mut self, out: &mut Pending) {
        match self {
            Props::Shaped { values, .. } => core::mem::take(values).each_owned(|v| out.push(Owned::Value(v))),
            Props::Dict(d) => out.extend(core::mem::take(&mut d.entries).into_iter().flatten().map(|e| Owned::Value(e.value))),
        }
    }
}

/// The property a slot holds, as scripts describe it.
pub fn slot_of(flags: u8, value: &Value) -> Slot {
    let enumerable = flags & shape::ENUMERABLE != 0;
    let configurable = flags & shape::CONFIGURABLE != 0;
    if flags & shape::ACCESSOR != 0 {
        let (get, set) = accessor_pair(value);
        Slot::Accessor { get, set, enumerable, configurable }
    } else {
        Slot::Data { value: value.clone(), enumerable, writable: flags & shape::WRITABLE != 0, configurable }
    }
}

/// An accessor property's getter and setter (kept in a small object).
pub fn accessor_pair(value: &Value) -> (Option<Value>, Option<Value>) {
    if let Value::Object(o) = value
        && let Kind::Accessor(get, set) = &o.borrow().kind
    {
        let get = (!get.is_undefined()).then(|| get.clone());
        let set = (!set.is_undefined()).then(|| set.clone());
        return (get, set);
    }
    (None, None)
}

// Objects.

pub const EXTENSIBLE: u8 = 1;
pub const SEALED: u8 = 2;
pub const FROZEN: u8 = 4;
/// Some object has this one as its prototype.
pub const IS_PROTO: u8 = 8;
/// A class's constructor: `new` only.
pub const IS_CLASS: u8 = 16;
/// Never leaves shapes for a dictionary (the global object, whose
/// properties scripts read all the time).
pub const ALWAYS_SHAPED: u8 = 32;
/// A constructor (`new` works on it).
pub const IS_CONSTRUCTOR: u8 = 64;

/// Changes to any prototype's properties, so caches that looked along
/// prototypes know to look again.
pub static PROTO_EPOCH: AtomicU32 = AtomicU32::new(1);

pub fn proto_changed() {
    PROTO_EPOCH.fetch_add(1, Ordering::Relaxed);
}

/// A reference to an object; objects are shared, and compared by identity.
#[derive(Clone)]
pub struct Obj(pub Rc<RefCell<Object>>);

/// The collector's notes on an object or environment.
#[derive(Default)]
pub struct GcCell {
    pub mark: Cell<u32>,
    pub refs: Cell<i32>,
    /// Where it is in the list of what the collector tracks (if it's
    /// tracked): it leaves the list when it goes.
    pub(crate) slot: Cell<u32>,
    pub(crate) list: Cell<Option<Rc<crate::gc::Tracked>>>,
}

impl GcCell {
    #[inline]
    fn untrack(&self) {
        if let Some(list) = self.list.take() {
            list.remove(self.slot.get());
        }
    }
}

pub struct Object {
    pub props: Props,
    pub proto: Option<Obj>,
    pub kind: Kind,
    pub flags: u8,
    pub(crate) gc: GcCell,
    pub(crate) extra: Option<Box<Extra>>,
}

/// What few objects need.
#[derive(Default)]
pub struct Extra {
    /// The first shape of objects that have this one as prototype.
    pub child_root: Option<Rc<Shape>>,
    /// Values WeakMaps keep for this object as a key (by map), so they go
    /// when it does.
    pub weak_values: Vec<(u32, Value)>,
}

fn root_shape_for(proto: Option<&Obj>) -> Rc<Shape> {
    let Some(proto) = proto else { return Shape::root() };
    let Ok(mut p) = proto.0.try_borrow_mut() else { return Shape::root() };
    if p.flags & IS_PROTO == 0 {
        p.flags |= IS_PROTO;
        proto_changed();
    }
    let extra = p.extra.get_or_insert_with(Default::default);
    extra.child_root.get_or_insert_with(Shape::root).clone()
}

impl Obj {
    pub fn new(proto: Option<Obj>, kind: Kind) -> Obj {
        let shape = root_shape_for(proto.as_ref());
        Obj(Rc::new(RefCell::new(Object { props: Props::new(shape), proto, kind, flags: EXTENSIBLE, gc: GcCell::default(), extra: None })))
    }

    #[inline]
    pub fn borrow(&self) -> Ref<'_, Object> {
        self.0.borrow()
    }

    #[inline]
    pub fn borrow_mut(&self) -> RefMut<'_, Object> {
        self.0.borrow_mut()
    }

    pub fn same(&self, other: &Obj) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }

    pub fn ptr(&self) -> usize {
        Rc::as_ptr(&self.0) as *const u8 as usize
    }

    pub fn downgrade(&self) -> Weak<RefCell<Object>> {
        Rc::downgrade(&self.0)
    }

    /// Sets a property directly (no setters), as built-ins set themselves
    /// up: writable, configurable, and enumerable if asked.
    pub fn define(&self, key: &str, value: Value, enumerable: bool) {
        let flags = if enumerable { shape::DEFAULT } else { shape::HIDDEN };
        self.define_key(compat_key(key), value, flags);
    }

    /// Sets an own data property with these attributes (replacing what was
    /// there, accessor or not).
    pub fn define_key(&self, key: PropKey, value: Value, flags: u8) {
        let mut o = self.borrow_mut();
        o.define_own(key, value, flags);
    }

    pub fn proto(&self) -> Option<Obj> {
        self.borrow().proto.clone()
    }

    pub fn is_callable(&self) -> bool {
        match &self.borrow().kind {
            Kind::Function(_) => true,
            Kind::Proxy(Some(p)) => p.callable,
            _ => false,
        }
    }

    pub fn is_array(&self) -> bool {
        matches!(self.borrow().kind, Kind::Array(_))
    }
}

/// The key the host means by a string: "@@iterator" and the like name the
/// well-known symbols (as they did before the engine had symbols).
pub fn compat_key(key: &str) -> PropKey {
    if let Some(name) = key.strip_prefix("@@")
        && let Some(sym) = crate::builtins::symbol::well_known(name)
    {
        return PropKey::Sym(sym);
    }
    PropKey::from_str(key)
}

impl Object {
    pub fn new(proto: Option<Obj>, kind: Kind) -> Object {
        let shape = root_shape_for(proto.as_ref());
        Object { props: Props::new(shape), proto, kind, flags: EXTENSIBLE, gc: GcCell::default(), extra: None }
    }

    /// An object with these properties already (their shape must start
    /// from `proto`'s first shape).
    pub fn with_props(proto: Option<Obj>, kind: Kind, props: Props) -> Object {
        Object { props, proto, kind, flags: EXTENSIBLE, gc: GcCell::default(), extra: None }
    }

    /// An own named property, as the host sees it.
    pub fn own(&self, key: &str) -> Option<Slot> {
        let key = compat_key(key);
        let (slot, flags) = self.props.find(&key)?;
        Some(slot_of(flags, self.props.value(slot)))
    }

    pub fn own_key(&self, key: &PropKey) -> Option<Slot> {
        let (slot, flags) = self.props.find(key)?;
        Some(slot_of(flags, self.props.value(slot)))
    }

    pub fn is_extensible(&self) -> bool {
        self.flags & EXTENSIBLE != 0
    }

    pub fn frozen(&self) -> bool {
        self.flags & FROZEN != 0
    }

    /// Sets an own property directly, replacing what was there.
    pub fn define_own(&mut self, key: PropKey, value: Value, flags: u8) {
        if self.flags & IS_PROTO != 0 {
            proto_changed();
        }
        match self.props.find(&key) {
            Some((slot, old)) => {
                if old != flags {
                    let slot = self.props.set_flags(slot, flags);
                    *self.props.value_mut(slot) = value;
                } else {
                    *self.props.value_mut(slot) = value;
                }
            }
            None => {
                let shaped_only = self.flags & ALWAYS_SHAPED != 0;
                self.props.add(key, value, flags, shaped_only);
            }
        }
    }

    pub fn remove_own(&mut self, key: &PropKey) -> bool {
        if self.flags & IS_PROTO != 0 {
            proto_changed();
        }
        self.props.remove(key)
    }

    /// Moves what this object holds to `out`, to be dropped a piece at a
    /// time (so a long chain of objects doesn't recurse when freed).
    pub(crate) fn take_children(&mut self, out: &mut Pending) {
        self.props.take_values(out);
        if let Some(proto) = self.proto.take() {
            out.push(Owned::Value(Value::Object(proto)));
        }
        if let Some(extra) = self.extra.as_mut() {
            out.extend(core::mem::take(&mut extra.weak_values).into_iter().map(|(_, v)| Owned::Value(v)));
        }
        let kind = core::mem::replace(&mut self.kind, Kind::Plain);
        kind.take_children(out);
    }

    /// Whether freeing this object would free other objects too.
    fn frees_others(&self) -> bool {
        let mut frees = false;
        let mut check = |v: &Value| {
            if let Value::Object(o) = v
                && Rc::strong_count(&o.0) == 1
            {
                frees = true;
            }
        };
        self.props.values(&mut check);
        if let Some(p) = &self.proto
            && Rc::strong_count(&p.0) == 1
        {
            frees = true;
        }
        frees || self.kind.may_free_others()
    }
}

/// Something an object held, taken out of it to be dropped.
pub(crate) enum Owned {
    Value(Value),
    Env(Env),
    #[allow(dead_code)]
    Other(Box<dyn core::any::Any>),
}

impl Drop for Object {
    fn drop(&mut self) {
        self.gc.untrack();
        if !self.frees_others() {
            return;
        }
        let mut stack = Pending::new();
        self.take_children(&mut stack);
        stack.drain();
    }
}

/// What objects and environments held, to be dropped a piece at a time
/// (so a long chain of objects doesn't recurse when freed). Only what will
/// be freed with them is kept (an object or environment nothing else
/// holds); the rest is let go at once, which frees nothing further.
pub(crate) struct Pending {
    small: [Option<Owned>; 8],
    n: usize,
    more: Vec<Owned>,
}

impl Pending {
    pub(crate) fn new() -> Pending {
        Pending { small: [const { None }; 8], n: 0, more: Vec::new() }
    }

    #[inline]
    pub(crate) fn push(&mut self, item: Owned) {
        let keep = match &item {
            Owned::Value(Value::Object(o)) => Rc::strong_count(&o.0) == 1,
            Owned::Value(_) => false,
            Owned::Env(e) => Rc::strong_count(e) == 1,
            Owned::Other(_) => true,
        };
        if !keep {
            return;
        }
        if self.n < self.small.len() {
            self.small[self.n] = Some(item);
            self.n += 1;
        } else {
            self.more.push(item);
        }
    }

    pub(crate) fn extend(&mut self, items: impl IntoIterator<Item = Owned>) {
        for item in items {
            self.push(item);
        }
    }

    fn pop(&mut self) -> Option<Owned> {
        if let Some(item) = self.more.pop() {
            return Some(item);
        }
        if self.n == 0 {
            return None;
        }
        self.n -= 1;
        self.small[self.n].take()
    }

    /// Drops everything kept, and what that held, and so on.
    pub(crate) fn drain(&mut self) {
        while let Some(item) = self.pop() {
            match item {
                Owned::Value(Value::Object(mut o)) => {
                    // Emptied where it is (moving it out copies it), then
                    // let go.
                    if let Some(cell) = Rc::get_mut(&mut o.0) {
                        cell.get_mut().take_children(self);
                    } else if let Ok(cell) = Rc::try_unwrap(o.0) {
                        let mut object = cell.into_inner();
                        object.take_children(self);
                    }
                }
                Owned::Env(e) => {
                    if let Ok(mut env) = Rc::try_unwrap(e) {
                        env.take_children(self);
                    }
                }
                _ => {}
            }
        }
    }
}

// Kinds.

pub enum Kind {
    Plain,
    Array(Vec<Value>),
    Function(Func),
    /// An error (its message and name are ordinary properties).
    Error,
    /// A String, Number, Boolean, Symbol or BigInt object around a
    /// primitive.
    Boxed(Value),
    Map(Box<MapData>),
    Set(Box<MapData>),
    /// A WeakMap or WeakSet: its number (its values live on the keys).
    WeakMap(u32),
    WeakSet(u32),
    WeakRef(Weak<RefCell<Object>>),
    FinalizationRegistry(Box<Finalizers>),
    /// Milliseconds since 1970 (NaN: an invalid date).
    Date(f64),
    RegExp(Rc<crate::regex::Regex>),
    Promise(PromiseState),
    /// A proxy: its target and handler (none once revoked).
    Proxy(Option<Box<ProxyData>>),
    ArrayBuffer(Rc<RefCell<Vec<u8>>>),
    /// A typed array or a DataView.
    Typed(Box<crate::builtins::typed::TypedData>),
    Generator(Box<crate::vm::GenData>),
    /// A function's `arguments`.
    Arguments(Vec<Value>),
    /// One of the built-in iterators (over arrays, strings, maps...).
    Iter(Box<crate::builtins::iter::IterData>),
    /// An accessor property's getter and setter.
    Accessor(Value, Value),
    /// `for (key in object)`: the keys still to visit.
    ForIn(Box<ForInData>),
    /// A module's namespace object (`import * as ns`).
    Namespace(Rc<crate::module::Module>),
    /// Something of the host program's (a web page's element, say): which
    /// one, by the host's own numbering.
    Host(usize),
}

impl Kind {
    fn may_free_others(&self) -> bool {
        let unique = |v: &Value| matches!(v, Value::Object(o) if Rc::strong_count(&o.0) == 1);
        match self {
            Kind::Plain | Kind::Error | Kind::Date(_) | Kind::RegExp(_) | Kind::Host(_) | Kind::WeakMap(_) | Kind::WeakSet(_) | Kind::WeakRef(_) | Kind::ArrayBuffer(_) => false,
            Kind::Array(items) | Kind::Arguments(items) => items.iter().any(unique),
            Kind::Boxed(v) => unique(v),
            Kind::Accessor(a, b) => unique(a) || unique(b),
            _ => true,
        }
    }

    fn take_children(self, out: &mut Pending) {
        match self {
            Kind::Array(items) | Kind::Arguments(items) => out.extend(items.into_iter().map(Owned::Value)),
            Kind::Function(f) => f.take_children(out),
            Kind::Boxed(v) => out.push(Owned::Value(v)),
            Kind::Map(m) | Kind::Set(m) => {
                for (k, v) in m.entries.into_iter().flatten() {
                    out.push(Owned::Value(k));
                    out.push(Owned::Value(v));
                }
            }
            Kind::Promise(state) => match state {
                PromiseState::Pending(reactions) => {
                    for r in reactions {
                        out.push(Owned::Value(r.fulfilled));
                        out.push(Owned::Value(r.rejected));
                        if let Some(next) = r.next {
                            out.push(Owned::Value(Value::Object(next)));
                        }
                    }
                }
                PromiseState::Fulfilled(v) | PromiseState::Rejected(v) => out.push(Owned::Value(v)),
            },
            Kind::Proxy(Some(p)) => {
                out.push(Owned::Value(Value::Object(p.target)));
                out.push(Owned::Value(Value::Object(p.handler)));
            }
            Kind::Accessor(a, b) => {
                out.push(Owned::Value(a));
                out.push(Owned::Value(b));
            }
            Kind::Generator(g) => g.take_children(out),
            Kind::Typed(t) => out.push(Owned::Value(Value::Object(t.buffer))),
            Kind::Iter(it) => out.push(Owned::Value(it.target)),
            Kind::ForIn(f) => out.push(Owned::Value(Value::Object(f.object))),
            Kind::FinalizationRegistry(f) => {
                out.push(Owned::Value(f.callback));
                for (_, held, token) in f.cells {
                    out.push(Owned::Value(held));
                    out.push(Owned::Value(token));
                }
            }
            other => out.push(Owned::Other(Box::new(KindBox(other)))),
        }
    }
}

struct KindBox(#[allow(dead_code)] Kind);

pub struct ProxyData {
    pub target: Obj,
    pub handler: Obj,
    pub callable: bool,
    pub constructor: bool,
}

pub struct ForInData {
    pub object: Obj,
    pub keys: Vec<PropKey>,
    pub at: usize,
}

pub struct Finalizers {
    pub callback: Value,
    /// Target (held weakly), held value, unregister token.
    pub cells: Vec<(Weak<RefCell<Object>>, Value, Value)>,
}

/// Keys and values in the order they were set (removed ones leave a gap
/// until the list is tidied, so iterators keep their place).
#[derive(Default)]
pub struct MapData {
    pub entries: Vec<Option<(Value, Value)>>,
    index: HashIndex,
    pub live: usize,
    /// Bumped when the list is tidied or cleared (iterators find their
    /// place again).
    pub epoch: u32,
}

/// SameValueZero's hash.
pub fn hash_value(v: &Value) -> u32 {
    match v {
        Value::Undefined => 1,
        Value::Null => 2,
        Value::Bool(b) => 3 + *b as u32,
        Value::Number(n) => {
            let n = if *n == 0.0 { 0.0 } else { *n };
            let bits = if n.is_nan() { 0x7FF8_0000_0000_0000u64 } else { n.to_bits() };
            ((bits ^ (bits >> 32)) as u32).wrapping_mul(0x9E37_79B9) | 1
        }
        Value::String(s) => s.hash(),
        Value::Symbol(s) => s.0.id.wrapping_mul(0x85EB_CA6B),
        Value::BigInt(b) => b.hash(),
        Value::Object(o) => ((o.ptr() >> 4) as u32).wrapping_mul(0x9E37_79B9) | 1,
    }
}

impl MapData {
    pub fn find(&self, key: &Value) -> Option<usize> {
        self.index.find(hash_value(key), |at| self.entries[at as usize].as_ref().is_some_and(|(k, _)| crate::interp::same_value_zero(k, key))).map(|at| at as usize)
    }

    pub fn get(&self, key: &Value) -> Option<&Value> {
        self.find(key).and_then(|at| self.entries[at].as_ref()).map(|(_, v)| v)
    }

    pub fn set(&mut self, key: Value, value: Value) {
        // -0 is kept as +0.
        let key = match key {
            Value::Number(n) if n == 0.0 => Value::Number(0.0),
            other => other,
        };
        match self.find(&key) {
            Some(at) => {
                if let Some(entry) = self.entries[at].as_mut() {
                    entry.1 = value;
                }
            }
            None => {
                let at = self.entries.len();
                self.index.insert(hash_value(&key), at as u32);
                self.entries.push(Some((key, value)));
                self.live += 1;
            }
        }
    }

    pub fn remove(&mut self, key: &Value) -> bool {
        let Some(at) = self.find(key) else { return false };
        self.entries[at] = None;
        self.index.remove(hash_value(key), at as u32);
        self.live -= 1;
        if self.entries.len() > 32 && self.live * 4 < self.entries.len() {
            self.tidy();
        }
        true
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.index.clear();
        self.live = 0;
        self.epoch += 1;
    }

    fn tidy(&mut self) {
        let old = core::mem::take(&mut self.entries);
        self.index.clear();
        self.live = 0;
        for (k, v) in old.into_iter().flatten() {
            let at = self.entries.len();
            self.index.insert(hash_value(&k), at as u32);
            self.entries.push(Some((k, v)));
            self.live += 1;
        }
        self.epoch += 1;
    }
}

/// Where a promise has got to: waiting (with what to do when it settles),
/// or settled.
pub enum PromiseState {
    Pending(Vec<Reaction>),
    Fulfilled(Value),
    Rejected(Value),
}

/// What `then` asked for: handlers for each outcome, and the promise it
/// gave back (none for `await`), which their result settles.
pub struct Reaction {
    pub fulfilled: Value,
    pub rejected: Value,
    pub next: Option<Obj>,
}

// Functions.

/// A native function with values of its own (a promise's resolve, say).
pub type Captured = fn(&mut Interp, &[Value], &Value, &[Value]) -> Result<Value, Value>;

pub type Native = fn(&mut Interp, &Value, &[Value]) -> Result<Value, Value>;

pub enum Func {
    /// One the script wrote.
    Script(Closure),
    Native(Native),
    Captured { f: Captured, data: Vec<Value> },
    /// `f.bind(this, ...args)`.
    Bound(Box<Bound>),
}

pub struct Closure {
    pub code: Rc<crate::bytecode::FunctionCode>,
    /// The variables it can see.
    pub env: Option<Env>,
    /// For arrow functions: the `this` of where they were made.
    pub this: Option<Value>,
    /// What few functions need (kept apart, so most closures are one
    /// allocation smaller).
    pub extra: Option<Box<ClosureExtra>>,
}

#[derive(Default)]
pub struct ClosureExtra {
    /// For arrow functions: the `new.target` of where they were made.
    pub new_target: Option<Value>,
    /// The object a method belongs to, for `super`.
    pub home: Option<Obj>,
    /// A class constructor's instance fields: a function that sets them
    /// up on `this`.
    pub fields: Option<Obj>,
}

impl Closure {
    pub fn new(code: Rc<crate::bytecode::FunctionCode>, env: Option<Env>) -> Closure {
        Closure { code, env, this: None, extra: None }
    }

    pub fn home(&self) -> Option<Obj> {
        self.extra.as_ref().and_then(|e| e.home.clone())
    }

    pub fn new_target(&self) -> Option<Value> {
        self.extra.as_ref().and_then(|e| e.new_target.clone())
    }

    pub fn fields(&self) -> Option<Obj> {
        self.extra.as_ref().and_then(|e| e.fields.clone())
    }

    fn extra_mut(&mut self) -> &mut ClosureExtra {
        self.extra.get_or_insert_with(Default::default)
    }

    pub fn set_home(&mut self, home: Option<Obj>) {
        if home.is_some() || self.extra.is_some() {
            self.extra_mut().home = home;
        }
    }

    pub fn set_new_target(&mut self, nt: Option<Value>) {
        if nt.as_ref().is_some_and(|v| !v.is_undefined()) || self.extra.is_some() {
            self.extra_mut().new_target = nt;
        }
    }

    pub fn set_fields(&mut self, fields: Option<Obj>) {
        if fields.is_some() || self.extra.is_some() {
            self.extra_mut().fields = fields;
        }
    }
}

pub struct Bound {
    pub target: Obj,
    pub this: Value,
    pub args: Vec<Value>,
}

impl Func {
    fn take_children(self, out: &mut Pending) {
        match self {
            Func::Script(c) => {
                if let Some(env) = c.env {
                    out.push(Owned::Env(env));
                }
                if let Some(t) = c.this {
                    out.push(Owned::Value(t));
                }
                if let Some(e) = c.extra {
                    let e = *e;
                    if let Some(v) = e.new_target {
                        out.push(Owned::Value(v));
                    }
                    for o in [e.home, e.fields].into_iter().flatten() {
                        out.push(Owned::Value(Value::Object(o)));
                    }
                }
            }
            Func::Captured { data, .. } => out.extend(data.into_iter().map(Owned::Value)),
            Func::Bound(b) => {
                let b = *b;
                out.push(Owned::Value(Value::Object(b.target)));
                out.push(Owned::Value(b.this));
                out.extend(b.args.into_iter().map(Owned::Value));
            }
            Func::Native(_) => {}
        }
    }
}

// Environments.

/// An environment's slots: up to four kept inline (one allocation for
/// the environment, not two), more in a Vec.
#[derive(Clone)]
pub enum Slots {
    Small(u8, [Value; 4]),
    Big(Vec<Value>),
}

impl Default for Slots {
    fn default() -> Slots {
        Slots::Small(0, [const { Value::Undefined }; 4])
    }
}

impl core::ops::Deref for Slots {
    type Target = [Value];
    #[inline(always)]
    fn deref(&self) -> &[Value] {
        self.as_slice()
    }
}

impl core::ops::DerefMut for Slots {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [Value] {
        self.as_mut_slice()
    }
}

impl Slots {
    /// Two values (a function's `length` and `name`).
    pub fn two(a: Value, b: Value) -> Slots {
        Slots::Small(2, [a, b, Value::Undefined, Value::Undefined])
    }

    #[inline]
    pub fn push(&mut self, v: Value) {
        match self {
            Slots::Small(n, a) if (*n as usize) < 4 => {
                a[*n as usize] = v;
                *n += 1;
            }
            Slots::Small(..) => {
                let mut list = Vec::with_capacity(8);
                core::mem::take(self).each_owned(|old| list.push(old));
                list.push(v);
                *self = Slots::Big(list);
            }
            Slots::Big(list) => list.push(v),
        }
    }

    fn with_len(n: usize) -> Slots {
        if n <= 4 { Slots::Small(n as u8, [const { Value::Undefined }; 4]) } else { Slots::Big(alloc::vec![Value::Undefined; n]) }
    }

    #[inline(always)]
    fn as_slice(&self) -> &[Value] {
        match self {
            // SAFETY: n is at most 4.
            Slots::Small(n, a) => unsafe { a.get_unchecked(..*n as usize) },
            Slots::Big(v) => v,
        }
    }

    #[inline(always)]
    fn as_mut_slice(&mut self) -> &mut [Value] {
        match self {
            // SAFETY: n is at most 4.
            Slots::Small(n, a) => unsafe { a.get_unchecked_mut(..*n as usize) },
            Slots::Big(v) => v,
        }
    }

    fn grow(&mut self, n: usize) {
        if n <= self.len() {
            return;
        }
        match self {
            Slots::Small(len, _) if n <= 4 => *len = n as u8,
            _ => {
                let mut v = self.as_slice().to_vec();
                v.resize(n, Value::Undefined);
                *self = Slots::Big(v);
            }
        }
    }

    /// Each value, by value (without making a Vec of them).
    pub fn each_owned(self, mut f: impl FnMut(Value)) {
        match self {
            Slots::Small(n, a) => {
                for (i, v) in a.into_iter().enumerate() {
                    if i < n as usize {
                        f(v);
                    }
                }
            }
            Slots::Big(v) => v.into_iter().for_each(f),
        }
    }

    pub fn into_vec(self) -> Vec<Value> {
        match self {
            Slots::Small(n, a) => a.into_iter().take(n as usize).collect(),
            Slots::Big(v) => v,
        }
    }
}

/// Where the variables closures can see live: a list of slots, and the
/// environment around it.
pub type Env = Rc<EnvData>;

pub struct EnvData {
    slots: UnsafeCell<Slots>,
    pub parent: Option<Env>,
    pub(crate) gc: GcCell,
}

impl EnvData {
    pub fn new(size: usize, parent: Option<Env>) -> Env {
        Rc::new(EnvData { slots: UnsafeCell::new(Slots::with_len(size)), parent, gc: GcCell::default() })
    }

    #[inline]
    pub fn get(&self, slot: usize) -> Value {
        // SAFETY: one thread, and no reference into the slots is handed
        // out (values are cloned out and swapped in).
        unsafe { (&*self.slots.get()).as_slice().get(slot).cloned().unwrap_or(Value::Undefined) }
    }

    #[inline]
    pub fn set(&self, slot: usize, value: Value) {
        // SAFETY: as above; the old value is dropped after the swap.
        let old = unsafe {
            let slots = &mut *self.slots.get();
            slots.grow(slot + 1);
            core::mem::replace(&mut slots.as_mut_slice()[slot], value)
        };
        drop(old);
    }

    pub fn len(&self) -> usize {
        unsafe { (&*self.slots.get()).len() }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A copy (for a loop's next iteration: each gets its own `let`s).
    pub fn copy(&self) -> Env {
        let slots = unsafe { (*self.slots.get()).clone() };
        Rc::new(EnvData { slots: UnsafeCell::new(slots), parent: self.parent.clone(), gc: GcCell::default() })
    }

    pub(crate) fn each(&self, mut visit: impl FnMut(&Value)) {
        unsafe { (*self.slots.get()).as_slice().iter().for_each(&mut visit) }
    }

    pub(crate) fn take_children(&mut self, out: &mut Pending) {
        core::mem::take(self.slots.get_mut()).each_owned(|v| out.push(Owned::Value(v)));
        if let Some(parent) = self.parent.take() {
            out.push(Owned::Env(parent));
        }
    }

    pub(crate) fn clear(&self) -> Vec<Value> {
        unsafe { core::mem::take(&mut *self.slots.get()).into_vec() }
    }
}

impl Drop for EnvData {
    fn drop(&mut self) {
        self.gc.untrack();
        let frees = self.parent.as_ref().is_some_and(|p| Rc::strong_count(p) == 1) || unsafe { (*self.slots.get()).as_slice().iter().any(|v| matches!(v, Value::Object(o) if Rc::strong_count(&o.0) == 1)) };
        if !frees {
            return;
        }
        let mut stack = Pending::new();
        self.take_children(&mut stack);
        stack.drain();
    }
}
