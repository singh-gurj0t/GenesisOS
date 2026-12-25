//! What the namespace holds, and the plain values handed back to callers.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

/// Buffers and packages are shared: a field made over a buffer, or an
/// `Index` into a package, writes into the one the name holds.
pub type Shared<T> = Rc<RefCell<T>>;

pub fn shared<T>(value: T) -> Shared<T> {
    Rc::new(RefCell::new(value))
}

#[derive(Clone)]
pub enum Object {
    Uninitialized,
    Integer(u64),
    String(String),
    Buffer(Shared<Vec<u8>>),
    Package(Shared<Vec<Object>>),
    Reference(Ref),
    /// A name written inside a package, kept as the path it was resolved to
    /// when the package was made.
    Name(String),
    Method(Method),
    /// A method the operating system provides (`_OSI`).
    Osi,
    Region(Rc<Region>),
    Field(Rc<Field>),
    BufferField { buffer: Shared<Vec<u8>>, bit: u64, bits: u64 },
    Alias(String),
    Device,
    Scope,
    Mutex,
    Event,
    Processor,
    PowerResource,
    ThermalZone,
}

impl Object {
    /// `ObjectType`'s numbers.
    pub fn kind(&self) -> u64 {
        match self {
            Object::Uninitialized | Object::Name(_) | Object::Alias(_) | Object::Scope => 0,
            Object::Integer(_) => 1,
            Object::String(_) => 2,
            Object::Buffer(_) => 3,
            Object::Package(_) => 4,
            Object::Field(_) => 5,
            Object::Device => 6,
            Object::Event => 7,
            Object::Method(_) | Object::Osi => 8,
            Object::Mutex => 9,
            Object::Region(_) => 10,
            Object::PowerResource => 11,
            Object::Processor => 12,
            Object::ThermalZone => 13,
            Object::BufferField { .. } => 14,
            Object::Reference(_) => 0,
        }
    }

    /// A copy that shares nothing with this one, as storing makes.
    pub fn copy(&self) -> Object {
        match self {
            Object::Buffer(bytes) => Object::Buffer(shared(bytes.borrow().clone())),
            Object::Package(items) => Object::Package(shared(items.borrow().iter().map(Object::copy).collect())),
            other => other.clone(),
        }
    }
}

/// What `RefOf` and `Index` make.
#[derive(Clone)]
pub enum Ref {
    Named(String),
    Element(Shared<Vec<Object>>, usize),
    Byte(Shared<Vec<u8>>, usize),
}

#[derive(Clone)]
pub struct Method {
    pub code: Rc<[u8]>,
    pub start: usize,
    pub end: usize,
    pub args: u8,
    /// Integers are 64 bits wide (tables of revision 2 and later).
    pub wide: bool,
}

pub struct Region {
    pub space: u8,
    pub offset: u64,
    /// The scope it was made in: for PCI configuration space, the device.
    pub scope: String,
}

pub struct Field {
    pub kind: FieldKind,
    pub bit: u64,
    pub bits: u64,
    /// AccessType: 0 any, 1 byte, 2 word, 3 dword, 4 qword, 5 buffer.
    pub access: u8,
    /// UpdateRule: 0 preserve, 1 write as ones, 2 write as zeros.
    pub update: u8,
}

pub enum FieldKind {
    /// Bits of an operation region.
    Region(String),
    /// Reached by writing the offset to one field, then using another.
    Index { index: String, data: String },
    /// A region whose bank is chosen by writing a value to a field first.
    Bank { region: String, bank: String, value: u64 },
}

/// A value handed back from the interpreter, sharing nothing with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Integer(u64),
    String(String),
    Buffer(Vec<u8>),
    Package(Vec<Value>),
    /// A device, a method or the like, by its path.
    Path(String),
    None,
}

impl Value {
    pub fn integer(&self) -> Option<u64> {
        match self {
            Value::Integer(v) => Some(*v),
            _ => None,
        }
    }

    pub fn package(&self) -> Option<&[Value]> {
        match self {
            Value::Package(items) => Some(items),
            _ => None,
        }
    }

    /// A string, or a buffer holding one (firmware uses both for names).
    pub fn text(&self) -> Option<String> {
        match self {
            Value::String(text) => Some(text.clone()),
            Value::Buffer(bytes) => {
                let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
            }
            _ => None,
        }
    }

    /// `path` is where the object is, for one that's only a name.
    pub(crate) fn from_object(object: &Object, path: Option<&str>) -> Value {
        match object {
            Object::Integer(v) => Value::Integer(*v),
            Object::String(text) => Value::String(text.clone()),
            Object::Buffer(bytes) => Value::Buffer(bytes.borrow().clone()),
            Object::Package(items) => Value::Package(items.borrow().iter().map(|item| Value::from_object(item, None)).collect()),
            Object::Name(name) => Value::Path(name.clone()),
            Object::Reference(Ref::Named(name)) => Value::Path(name.clone()),
            Object::Uninitialized => Value::None,
            _ => path.map_or(Value::None, |p| Value::Path(String::from(p))),
        }
    }

    pub(crate) fn to_object(&self) -> Object {
        match self {
            Value::Integer(v) => Object::Integer(*v),
            Value::String(text) => Object::String(text.clone()),
            Value::Buffer(bytes) => Object::Buffer(shared(bytes.clone())),
            Value::Package(items) => Object::Package(shared(items.iter().map(Value::to_object).collect())),
            Value::Path(path) => Object::Reference(Ref::Named(path.clone())),
            Value::None => Object::Uninitialized,
        }
    }
}
