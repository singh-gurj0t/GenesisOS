//! ArrayBuffer, the typed arrays (Int8Array ... Float64Array, BigInt64Array,
//! BigUint64Array) and DataView: views of a buffer's bytes as numbers,
//! little-endian (as on x86).

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use super::{arg, constant, getter, method, method_sym, relative};
use crate::interp::{Interp, Thrown, same_value_zero, strict_equals};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TypedKind {
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
    DataView,
}

const KINDS: [TypedKind; 11] = [
    TypedKind::Int8,
    TypedKind::Uint8,
    TypedKind::Uint8Clamped,
    TypedKind::Int16,
    TypedKind::Uint16,
    TypedKind::Int32,
    TypedKind::Uint32,
    TypedKind::Float32,
    TypedKind::Float64,
    TypedKind::BigInt64,
    TypedKind::BigUint64,
];

impl TypedKind {
    pub fn name(self) -> &'static str {
        match self {
            TypedKind::Int8 => "Int8Array",
            TypedKind::Uint8 => "Uint8Array",
            TypedKind::Uint8Clamped => "Uint8ClampedArray",
            TypedKind::Int16 => "Int16Array",
            TypedKind::Uint16 => "Uint16Array",
            TypedKind::Int32 => "Int32Array",
            TypedKind::Uint32 => "Uint32Array",
            TypedKind::Float32 => "Float32Array",
            TypedKind::Float64 => "Float64Array",
            TypedKind::BigInt64 => "BigInt64Array",
            TypedKind::BigUint64 => "BigUint64Array",
            TypedKind::DataView => "DataView",
        }
    }

    pub fn size(self) -> usize {
        match self {
            TypedKind::Int8 | TypedKind::Uint8 | TypedKind::Uint8Clamped | TypedKind::DataView => 1,
            TypedKind::Int16 | TypedKind::Uint16 => 2,
            TypedKind::Int32 | TypedKind::Uint32 | TypedKind::Float32 => 4,
            TypedKind::Float64 | TypedKind::BigInt64 | TypedKind::BigUint64 => 8,
        }
    }

    pub fn is_bigint(self) -> bool {
        matches!(self, TypedKind::BigInt64 | TypedKind::BigUint64)
    }

    fn index(self) -> usize {
        KINDS.iter().position(|k| *k == self).unwrap_or(0)
    }
}

pub struct TypedData {
    pub buffer: Obj,
    pub data: Rc<RefCell<Vec<u8>>>,
    pub offset: usize,
    /// Elements (bytes, for a DataView).
    pub length: usize,
    pub kind: TypedKind,
}

/// Reads a value of `kind` from bytes.
fn read(kind: TypedKind, bytes: &[u8]) -> Value {
    let b8 = |n: usize| -> [u8; 8] {
        let mut a = [0u8; 8];
        a[..n].copy_from_slice(&bytes[..n]);
        a
    };
    match kind {
        TypedKind::Int8 => Value::Number(bytes[0] as i8 as f64),
        TypedKind::Uint8 | TypedKind::Uint8Clamped | TypedKind::DataView => Value::Number(bytes[0] as f64),
        TypedKind::Int16 => Value::Number(i16::from_le_bytes([bytes[0], bytes[1]]) as f64),
        TypedKind::Uint16 => Value::Number(u16::from_le_bytes([bytes[0], bytes[1]]) as f64),
        TypedKind::Int32 => Value::Number(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
        TypedKind::Uint32 => Value::Number(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
        TypedKind::Float32 => Value::Number(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f64),
        TypedKind::Float64 => Value::Number(f64::from_le_bytes(b8(8))),
        TypedKind::BigInt64 => Value::BigInt(Rc::new(crate::bigint::BigInt::from_i64(i64::from_le_bytes(b8(8))))),
        TypedKind::BigUint64 => Value::BigInt(Rc::new(crate::bigint::BigInt::from_u64(u64::from_le_bytes(b8(8))))),
    }
}

/// Writes a (converted) value as `kind` into bytes.
fn write(kind: TypedKind, bytes: &mut [u8], v: &Value) {
    let n = match v {
        Value::Number(n) => *n,
        Value::BigInt(b) => b.to_f64(),
        _ => f64::NAN,
    };
    let int = || crate::number::to_uint32(n);
    match kind {
        TypedKind::Int8 | TypedKind::Uint8 | TypedKind::DataView => bytes[0] = int() as u8,
        TypedKind::Uint8Clamped => {
            bytes[0] = if n.is_nan() {
                0
            } else {
                let c = n.clamp(0.0, 255.0);
                // Halves round to even.
                let f = libm::floor(c);
                let r = if c - f > 0.5 || (c - f == 0.5 && f as u32 % 2 == 1) { f + 1.0 } else { f };
                r as u8
            }
        }
        TypedKind::Int16 | TypedKind::Uint16 => bytes[..2].copy_from_slice(&(int() as u16).to_le_bytes()),
        TypedKind::Int32 | TypedKind::Uint32 => bytes[..4].copy_from_slice(&int().to_le_bytes()),
        TypedKind::Float32 => bytes[..4].copy_from_slice(&(n as f32).to_le_bytes()),
        TypedKind::Float64 => bytes[..8].copy_from_slice(&n.to_le_bytes()),
        TypedKind::BigInt64 | TypedKind::BigUint64 => {
            let v = match v {
                Value::BigInt(b) => b.to_u64_wrapping(),
                _ => 0,
            };
            bytes[..8].copy_from_slice(&v.to_le_bytes());
        }
    }
}

impl TypedData {
    pub fn is_array(&self) -> bool {
        self.kind != TypedKind::DataView
    }

    /// Elements, or 0 if the buffer has been detached or shrunk.
    pub fn len(&self) -> usize {
        let have = self.data.borrow().len();
        if self.offset + self.length * self.kind.size() > have { 0 } else { self.length }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, i: usize) -> Value {
        let size = self.kind.size();
        let data = self.data.borrow();
        let at = self.offset + i * size;
        match data.get(at..at + size) {
            Some(bytes) => read(self.kind, bytes),
            None => Value::Undefined,
        }
    }

    pub fn set(&self, i: usize, v: &Value) {
        let size = self.kind.size();
        let mut data = self.data.borrow_mut();
        let at = self.offset + i * size;
        if let Some(bytes) = data.get_mut(at..at + size) {
            write(self.kind, bytes, v);
        }
    }

    pub fn clone_handle(&self) -> TypedData {
        TypedData { buffer: self.buffer.clone(), data: self.data.clone(), offset: self.offset, length: self.length, kind: self.kind }
    }
}

/// CanonicalNumericIndexString: whether a key looks like a number (then
/// typed arrays treat it as an index, valid or not).
pub fn canonical_index(key: &PropKey) -> Option<f64> {
    match key {
        PropKey::Index(i) => Some(*i as f64),
        PropKey::Str(s) => {
            if s.as_str() == "-0" {
                return Some(-0.0);
            }
            let first = s.as_bytes().first()?;
            if !(first.is_ascii_digit() || *first == b'-' || *first == b'I' || *first == b'N') {
                return None;
            }
            let n = crate::number::parse(s);
            (crate::number::to_string(n) == s.as_str()).then_some(n)
        }
        PropKey::Sym(_) => None,
    }
}

pub fn this_typed(interp: &Interp, this: &Value) -> Thrown<TypedData> {
    if let Value::Object(o) = this
        && let Kind::Typed(t) = &o.borrow().kind
        && t.is_array()
    {
        return Ok(t.clone_handle());
    }
    interp.type_error("this is not a typed array.")
}

fn buffer_data(interp: &Interp, v: &Value) -> Option<Rc<RefCell<Vec<u8>>>> {
    let _ = interp;
    if let Value::Object(o) = v
        && let Kind::ArrayBuffer(d) = &o.borrow().kind
    {
        return Some(d.clone());
    }
    None
}

pub fn new_buffer(interp: &Interp, bytes: Vec<u8>) -> Obj {
    let b = Obj::new(Some(interp.protos.array_buffer.clone()), Kind::ArrayBuffer(Rc::new(RefCell::new(bytes))));
    interp.gc_track(&b);
    b
}

/// A new typed array of `kind` with `length` zeroed elements.
pub fn new_typed(interp: &mut Interp, kind: TypedKind, length: usize, proto: Option<Obj>) -> Thrown<Obj> {
    if length > 1 << 30 {
        return interp.throw("RangeError", "Invalid typed array length");
    }
    let buffer = new_buffer(interp, vec![0u8; length * kind.size()]);
    let data = match &buffer.borrow().kind {
        Kind::ArrayBuffer(d) => d.clone(),
        _ => unreachable!(),
    };
    let proto = proto.unwrap_or_else(|| interp.protos.typed[kind.index()].clone());
    let t = Obj::new(Some(proto), Kind::Typed(Box::new(TypedData { buffer, data, offset: 0, length, kind })));
    interp.gc_track(&t);
    Ok(t)
}

fn construct_typed(interp: &mut Interp, kind: TypedKind, this: &Value, args: &[Value]) -> Thrown<Value> {
    if interp.new_target.is_undefined() {
        return interp.type_error(alloc::format!("Constructor {} requires 'new'", kind.name()));
    }
    let proto = match this {
        Value::Object(o) => o.borrow().proto.clone(),
        _ => None,
    };
    let first = arg(args, 0);
    let made = match &first {
        Value::Object(o) if buffer_data(interp, &first).is_some() => {
            // A view of a buffer.
            let data = buffer_data(interp, &first).unwrap();
            let offset = interp.to_integer(&arg(args, 1))?;
            if offset < 0.0 || offset as usize % kind.size() != 0 {
                return interp.throw("RangeError", alloc::format!("start offset of {} should be a multiple of {}", kind.name(), kind.size()));
            }
            let offset = offset as usize;
            let total = data.borrow().len();
            let length = match arg(args, 2) {
                Value::Undefined => {
                    if total % kind.size() != 0 {
                        return interp.throw("RangeError", alloc::format!("byte length of {} should be a multiple of {}", kind.name(), kind.size()));
                    }
                    if offset > total {
                        return interp.throw("RangeError", alloc::format!("Start offset {offset} is outside the bounds of the buffer"));
                    }
                    (total - offset) / kind.size()
                }
                v => interp.to_integer(&v)? as usize,
            };
            if offset + length * kind.size() > total {
                return interp.throw("RangeError", alloc::format!("Invalid typed array length: {length}"));
            }
            let proto = proto.unwrap_or_else(|| interp.protos.typed[kind.index()].clone());
            Obj::new(Some(proto), Kind::Typed(Box::new(TypedData { buffer: o.clone(), data, offset, length, kind })))
        }
        Value::Object(o) => {
            // From another typed array, an array, or an iterable.
            let values: Vec<Value> = if let Kind::Typed(t) = &o.borrow().kind {
                (0..t.len()).map(|i| t.get(i)).collect()
            } else {
                Vec::new()
            };
            let values = if values.is_empty() && !matches!(o.borrow().kind, Kind::Typed(_)) {
                let iter = interp.get_key(&first, &PropKey::Sym(interp.sym.iterator.clone()))?;
                if iter.is_nullish() { super::array::elements(interp, &first)? } else { interp.iterate(&first)? }
            } else {
                values
            };
            let t = new_typed(interp, kind, values.len(), proto)?;
            let data = match &t.borrow().kind {
                Kind::Typed(d) => d.clone_handle(),
                _ => unreachable!(),
            };
            for (i, v) in values.into_iter().enumerate() {
                let v = convert(interp, kind, v)?;
                data.set(i, &v);
            }
            t
        }
        _ => {
            let n = interp.to_integer(&first)?;
            if n < 0.0 || n > (1u64 << 32) as f64 {
                return interp.throw("RangeError", alloc::format!("Invalid typed array length: {}", crate::number::to_string(n)));
            }
            new_typed(interp, kind, n as usize, proto)?
        }
    };
    interp.gc_track(&made);
    Ok(Value::Object(made))
}

fn convert(interp: &mut Interp, kind: TypedKind, v: Value) -> Thrown<Value> {
    if kind.is_bigint() { Ok(Value::BigInt(super::bigint::to_bigint(interp, &v)?)) } else { Ok(Value::Number(interp.to_number(&v)?)) }
}

/// The typed array with this one's kind (for slice, map...).
fn same_kind(interp: &mut Interp, this: &Value, t: &TypedData, length: usize) -> Thrown<Obj> {
    let proto = match this {
        Value::Object(o) => o.borrow().proto.clone(),
        _ => None,
    };
    new_typed(interp, t.kind, length, proto)
}

impl Interp {
    /// A new ArrayBuffer holding `bytes` (for hosts: a response's body,
    /// a binary message).
    pub fn array_buffer(&mut self, bytes: Vec<u8>) -> Value {
        Value::Object(new_buffer(self, bytes))
    }

    /// Fills an integer typed array's bytes with `fill` (for hosts:
    /// `crypto.getRandomValues`). Returns how many bytes, or None if
    /// `value` isn't an integer typed array.
    pub fn fill_typed(&self, value: &Value, fill: &mut dyn FnMut(&mut [u8])) -> Option<usize> {
        let Value::Object(o) = value else { return None };
        let object = o.borrow();
        let Kind::Typed(t) = &object.kind else { return None };
        if !t.is_array() || matches!(t.kind, TypedKind::Float32 | TypedKind::Float64) {
            return None;
        }
        let len = t.len() * t.kind.size();
        let mut data = t.data.borrow_mut();
        let bytes = data.get_mut(t.offset..t.offset + len)?;
        fill(bytes);
        Some(len)
    }

    /// The bytes of an ArrayBuffer, or of a typed array's or DataView's
    /// part of its buffer; None for anything else.
    pub fn bytes_of(&self, value: &Value) -> Option<Vec<u8>> {
        let Value::Object(o) = value else { return None };
        match &o.borrow().kind {
            Kind::ArrayBuffer(d) => Some(d.borrow().clone()),
            Kind::Typed(t) => {
                let data = t.data.borrow();
                let len = if t.is_array() { t.len() * t.kind.size() } else { t.length };
                data.get(t.offset..t.offset + len).map(<[u8]>::to_vec)
            }
            _ => None,
        }
    }
}

/// Numeric sort, for typed arrays' default sort.
pub fn sort_numeric(interp: &mut Interp, this: &Value) -> Thrown<()> {
    let t = this_typed(interp, this)?;
    let mut values: Vec<Value> = (0..t.len()).map(|i| t.get(i)).collect();
    values.sort_by(|a, b| match (a, b) {
        (Value::Number(x), Value::Number(y)) => {
            if x.is_nan() {
                core::cmp::Ordering::Greater
            } else if y.is_nan() {
                core::cmp::Ordering::Less
            } else if x == y {
                // -0 before +0.
                y.is_sign_negative().cmp(&x.is_sign_negative())
            } else {
                x.partial_cmp(y).unwrap()
            }
        }
        (Value::BigInt(x), Value::BigInt(y)) => x.cmp(y),
        _ => core::cmp::Ordering::Equal,
    });
    for (i, v) in values.iter().enumerate() {
        t.set(i, v);
    }
    Ok(())
}

fn data_view(interp: &Interp, this: &Value) -> Thrown<TypedData> {
    if let Value::Object(o) = this
        && let Kind::Typed(t) = &o.borrow().kind
        && !t.is_array()
    {
        return Ok(t.clone_handle());
    }
    interp.type_error("Receiver is not a DataView")
}

fn view_get(interp: &mut Interp, this: &Value, args: &[Value], kind: TypedKind) -> Thrown<Value> {
    let v = data_view(interp, this)?;
    let at = interp.to_integer(&arg(args, 0))?;
    let little = crate::interp::truthy(&arg(args, 1));
    let size = kind.size();
    if at < 0.0 || at as usize + size > v.length {
        return interp.throw("RangeError", "Offset is outside the bounds of the DataView");
    }
    let data = v.data.borrow();
    let start = v.offset + at as usize;
    let Some(slice) = data.get(start..start + size) else { return interp.throw("RangeError", "Offset is outside the bounds of the DataView") };
    let mut bytes = slice.to_vec();
    if !little {
        bytes.reverse();
    }
    Ok(read(if kind == TypedKind::DataView { TypedKind::Uint8 } else { kind }, &bytes))
}

fn view_set(interp: &mut Interp, this: &Value, args: &[Value], kind: TypedKind) -> Thrown<Value> {
    let v = data_view(interp, this)?;
    let at = interp.to_integer(&arg(args, 0))?;
    let value = convert(interp, kind, arg(args, 1))?;
    let little = crate::interp::truthy(&arg(args, 2));
    let size = kind.size();
    if at < 0.0 || at as usize + size > v.length {
        return interp.throw("RangeError", "Offset is outside the bounds of the DataView");
    }
    let mut bytes = vec![0u8; size];
    write(kind, &mut bytes, &value);
    if !little {
        bytes.reverse();
    }
    let start = v.offset + at as usize;
    let mut data = v.data.borrow_mut();
    if let Some(slice) = data.get_mut(start..start + size) {
        slice.copy_from_slice(&bytes);
    }
    Ok(Value::Undefined)
}

pub fn install(interp: &mut Interp) {
    // ArrayBuffer.
    let proto = interp.protos.array_buffer.clone();
    let ctor = super::constructor(
        interp,
        "ArrayBuffer",
        1,
        |i, this, a| {
            if i.new_target.is_undefined() {
                return i.type_error("Constructor ArrayBuffer requires 'new'");
            }
            let n = i.to_integer(&arg(a, 0))?;
            if !(0.0..=(1u64 << 32) as f64).contains(&n) {
                return i.throw("RangeError", "Array buffer allocation failed");
            }
            if let Value::Object(o) = this {
                o.borrow_mut().kind = Kind::ArrayBuffer(Rc::new(RefCell::new(vec![0u8; n as usize])));
            }
            Ok(this.clone())
        },
        &proto,
    );
    method(interp, &ctor, "isView", 1, |_, _, a| Ok(Value::Bool(matches!(arg(a, 0), Value::Object(o) if matches!(o.borrow().kind, Kind::Typed(_))))));
    let species = interp.native("get [Symbol.species]", 0, |_, this, _| Ok(this.clone()));
    interp.define_accessor_key(&ctor, PropKey::Sym(interp.sym.species.clone()), Some(Value::Object(species)), None, false);
    getter(interp, &proto, "byteLength", |i, this, _| match buffer_data(i, this) {
        Some(d) => Ok(Value::Number(d.borrow().len() as f64)),
        None => i.type_error("ArrayBuffer.prototype.byteLength called on incompatible receiver"),
    });
    getter(interp, &proto, "maxByteLength", |i, this, _| match buffer_data(i, this) {
        Some(d) => Ok(Value::Number(d.borrow().len() as f64)),
        None => i.type_error("ArrayBuffer.prototype.maxByteLength called on incompatible receiver"),
    });
    getter(interp, &proto, "resizable", |_, _, _| Ok(Value::Bool(false)));
    getter(interp, &proto, "detached", |_, _, _| Ok(Value::Bool(false)));
    method(interp, &proto, "slice", 2, |i, this, a| {
        let Some(d) = buffer_data(i, this) else { return i.type_error("ArrayBuffer.prototype.slice called on incompatible receiver") };
        let len = d.borrow().len();
        let start = relative(i, &arg(a, 0), len, 0)?;
        let end = relative(i, &arg(a, 1), len, len)?;
        let bytes = d.borrow()[start..end.max(start)].to_vec();
        Ok(Value::Object(new_buffer(i, bytes)))
    });
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("ArrayBuffer"), shape::CONFIGURABLE);
    // SharedArrayBuffer: one thread here, so an ArrayBuffer by another name.
    let shared_proto = interp.protos.shared_array_buffer.clone();
    super::constructor(
        interp,
        "SharedArrayBuffer",
        1,
        |i, this, a| {
            let n = i.to_integer(&arg(a, 0))?;
            if let Value::Object(o) = this {
                o.borrow_mut().kind = Kind::ArrayBuffer(Rc::new(RefCell::new(vec![0u8; n.max(0.0) as usize])));
            }
            Ok(this.clone())
        },
        &shared_proto,
    );
    getter(interp, &shared_proto, "byteLength", |i, this, _| match buffer_data(i, this) {
        Some(d) => Ok(Value::Number(d.borrow().len() as f64)),
        None => i.type_error("SharedArrayBuffer.prototype.byteLength called on incompatible receiver"),
    });

    // %TypedArray%.
    let ta_proto = interp.protos.typed_array.clone();
    let ta = interp.native("TypedArray", 0, |i, _, _| i.type_error("Abstract class TypedArray not directly constructable"));
    super::setup_constructor(interp, &ta, &ta_proto, "TypedArray");
    let species = interp.native("get [Symbol.species]", 0, |_, this, _| Ok(this.clone()));
    interp.define_accessor_key(&ta, PropKey::Sym(interp.sym.species.clone()), Some(Value::Object(species)), None, false);
    method(interp, &ta, "from", 1, |i, this, a| {
        let mut values = i.iterate(&arg(a, 0)).or_else(|_| super::array::elements(i, &arg(a, 0)))?;
        let f = arg(a, 1);
        if f.is_callable() {
            for (k, v) in values.iter_mut().enumerate() {
                *v = i.call(&f, arg(a, 2), vec![v.clone(), Value::Number(k as f64)])?;
            }
        }
        let list = i.array(values);
        i.construct(this, vec![list])
    });
    method(interp, &ta, "of", 0, |i, this, a| {
        let list = i.array(a.to_vec());
        i.construct(this, vec![list])
    });
    getter(interp, &ta_proto, "buffer", |i, this, _| Ok(Value::Object(this_typed(i, this)?.buffer)));
    getter(interp, &ta_proto, "byteLength", |i, this, _| {
        let t = this_typed(i, this)?;
        Ok(Value::Number((t.len() * t.kind.size()) as f64))
    });
    getter(interp, &ta_proto, "byteOffset", |i, this, _| Ok(Value::Number(this_typed(i, this)?.offset as f64)));
    getter(interp, &ta_proto, "length", |i, this, _| Ok(Value::Number(this_typed(i, this)?.len() as f64)));
    let tag = interp.native("get [Symbol.toStringTag]", 0, |_, this, _| {
        if let Value::Object(o) = this
            && let Kind::Typed(t) = &o.borrow().kind
            && t.is_array()
        {
            return Ok(Value::str(t.kind.name()));
        }
        Ok(Value::Undefined)
    });
    interp.define_accessor_key(&ta_proto, PropKey::Sym(interp.sym.to_string_tag.clone()), Some(Value::Object(tag)), None, false);
    method(interp, &ta_proto, "set", 1, |i, this, a| {
        let t = this_typed(i, this)?;
        let offset = i.to_integer(&arg(a, 1))?;
        if offset < 0.0 {
            return i.throw("RangeError", "offset is out of bounds");
        }
        let src = arg(a, 0);
        let values: Vec<Value> = match &src {
            Value::Object(o) if matches!(o.borrow().kind, Kind::Typed(_)) => {
                let b = o.borrow();
                let Kind::Typed(s) = &b.kind else { unreachable!() };
                (0..s.len()).map(|k| s.get(k)).collect()
            }
            _ => super::array::elements(i, &src)?,
        };
        if offset as usize + values.len() > t.len() {
            return i.throw("RangeError", "offset is out of bounds");
        }
        for (k, v) in values.into_iter().enumerate() {
            let v = convert(i, t.kind, v)?;
            t.set(offset as usize + k, &v);
        }
        Ok(Value::Undefined)
    });
    method(interp, &ta_proto, "subarray", 2, |i, this, a| {
        let t = this_typed(i, this)?;
        let len = t.len();
        let start = relative(i, &arg(a, 0), len, 0)?;
        let end = relative(i, &arg(a, 1), len, len)?;
        let proto = match this {
            Value::Object(o) => o.borrow().proto.clone(),
            _ => None,
        };
        let sub = Obj::new(proto, Kind::Typed(Box::new(TypedData { buffer: t.buffer.clone(), data: t.data.clone(), offset: t.offset + start * t.kind.size(), length: end.max(start) - start, kind: t.kind })));
        Ok(Value::Object(sub))
    });
    method(interp, &ta_proto, "slice", 2, |i, this, a| {
        let t = this_typed(i, this)?;
        let len = t.len();
        let start = relative(i, &arg(a, 0), len, 0)?;
        let end = relative(i, &arg(a, 1), len, len)?;
        let n = end.max(start) - start;
        let out = same_kind(i, this, &t, n)?;
        if let Kind::Typed(o) = &out.borrow().kind {
            let src = t.data.borrow();
            let mut dst = o.data.borrow_mut();
            let size = t.kind.size();
            dst[..n * size].copy_from_slice(&src[t.offset + start * size..t.offset + (start + n) * size]);
        }
        Ok(Value::Object(out))
    });
    method(interp, &ta_proto, "fill", 1, |i, this, a| {
        let t = this_typed(i, this)?;
        let v = convert(i, t.kind, arg(a, 0))?;
        let len = t.len();
        let start = relative(i, &arg(a, 1), len, 0)?;
        let end = relative(i, &arg(a, 2), len, len)?;
        for k in start..end {
            t.set(k, &v);
        }
        Ok(this.clone())
    });
    method(interp, &ta_proto, "reverse", 0, |i, this, _| {
        let t = this_typed(i, this)?;
        let mut values: Vec<Value> = (0..t.len()).map(|k| t.get(k)).collect();
        values.reverse();
        for (k, v) in values.iter().enumerate() {
            t.set(k, v);
        }
        Ok(this.clone())
    });
    method(interp, &ta_proto, "toReversed", 0, |i, this, _| {
        let t = this_typed(i, this)?;
        let out = same_kind(i, this, &t, t.len())?;
        if let Kind::Typed(o) = &out.borrow().kind {
            for k in 0..t.len() {
                o.set(t.len() - 1 - k, &t.get(k));
            }
        }
        Ok(Value::Object(out))
    });
    method(interp, &ta_proto, "with", 2, |i, this, a| {
        let t = this_typed(i, this)?;
        let len = t.len() as f64;
        let n = i.to_integer(&arg(a, 0))?;
        let k = if n < 0.0 { len + n } else { n };
        let v = convert(i, t.kind, arg(a, 1))?;
        if k < 0.0 || k >= len {
            return i.throw("RangeError", "Invalid typed array index");
        }
        let out = same_kind(i, this, &t, t.len())?;
        if let Kind::Typed(o) = &out.borrow().kind {
            for j in 0..t.len() {
                o.set(j, &if j == k as usize { v.clone() } else { t.get(j) });
            }
        }
        Ok(Value::Object(out))
    });
    method(interp, &ta_proto, "indexOf", 1, |i, this, a| {
        let t = this_typed(i, this)?;
        let from = relative(i, &arg(a, 1), t.len(), 0)?;
        let target = arg(a, 0);
        Ok(Value::Number((from..t.len()).find(|&k| strict_equals(&t.get(k), &target)).map_or(-1.0, |k| k as f64)))
    });
    method(interp, &ta_proto, "lastIndexOf", 1, |i, this, a| {
        let t = this_typed(i, this)?;
        let target = arg(a, 0);
        let len = t.len();
        let from = if a.len() > 1 {
            let n = i.to_integer(&a[1])?;
            if n < 0.0 { len as f64 + n } else { n.min(len as f64 - 1.0) }
        } else {
            len as f64 - 1.0
        };
        if from < 0.0 {
            return Ok(Value::Number(-1.0));
        }
        Ok(Value::Number((0..=from as usize).rev().find(|&k| strict_equals(&t.get(k), &target)).map_or(-1.0, |k| k as f64)))
    });
    method(interp, &ta_proto, "includes", 1, |i, this, a| {
        let t = this_typed(i, this)?;
        let from = relative(i, &arg(a, 1), t.len(), 0)?;
        let target = arg(a, 0);
        Ok(Value::Bool((from..t.len()).any(|k| same_value_zero(&t.get(k), &target))))
    });
    method(interp, &ta_proto, "at", 1, |i, this, a| {
        let t = this_typed(i, this)?;
        let len = t.len() as f64;
        let n = i.to_integer(&arg(a, 0))?;
        let k = if n < 0.0 { len + n } else { n };
        if k < 0.0 || k >= len {
            return Ok(Value::Undefined);
        }
        Ok(t.get(k as usize))
    });
    method(interp, &ta_proto, "join", 1, |i, this, a| {
        let t = this_typed(i, this)?;
        let sep = match arg(a, 0) {
            Value::Undefined => JsStr::new(","),
            v => i.to_string(&v)?,
        };
        let mut parts = Vec::with_capacity(t.len());
        for k in 0..t.len() {
            parts.push(String::from(i.to_string(&t.get(k))?.as_str()));
        }
        Ok(Value::string(parts.join(&sep)))
    });
    method(interp, &ta_proto, "copyWithin", 2, |i, this, a| {
        let t = this_typed(i, this)?;
        let len = t.len();
        let target = relative(i, &arg(a, 0), len, 0)?;
        let start = relative(i, &arg(a, 1), len, 0)?;
        let end = relative(i, &arg(a, 2), len, len)?;
        let count = end.saturating_sub(start).min(len - target);
        let values: Vec<Value> = (start..start + count).map(|k| t.get(k)).collect();
        for (k, v) in values.iter().enumerate() {
            t.set(target + k, v);
        }
        Ok(this.clone())
    });
    let values = method(interp, &ta_proto, "values", 0, |i, this, _| {
        this_typed(i, this)?;
        Ok(super::iter::make_iter(i, super::iter::IterKind::ArrayValues, this.clone()))
    });
    method(interp, &ta_proto, "keys", 0, |i, this, _| {
        this_typed(i, this)?;
        Ok(super::iter::make_iter(i, super::iter::IterKind::ArrayKeys, this.clone()))
    });
    method(interp, &ta_proto, "entries", 0, |i, this, _| {
        this_typed(i, this)?;
        Ok(super::iter::make_iter(i, super::iter::IterKind::ArrayEntries, this.clone()))
    });
    ta_proto.define_key(PropKey::Sym(interp.sym.iterator.clone()), Value::Object(values), shape::HIDDEN);
    if let Some((slot, _)) = interp.protos.array.borrow().props.find_str("toString") {
        let f = interp.protos.array.borrow().props.value(slot).clone();
        ta_proto.define("toString", f, false);
    }
    method(interp, &ta_proto, "toLocaleString", 0, |i, this, _| {
        let t = this_typed(i, this)?;
        let mut parts = Vec::new();
        for k in 0..t.len() {
            let s = i.invoke(&t.get(k), "toLocaleString", Vec::new())?;
            parts.push(String::from(i.to_string(&s)?.as_str()));
        }
        Ok(Value::string(parts.join(",")))
    });

    for kind in KINDS {
        let proto = interp.protos.typed[kind.index()].clone();
        let f: Native = match kind {
            TypedKind::Int8 => |i, t, a| construct_typed(i, TypedKind::Int8, t, a),
            TypedKind::Uint8 => |i, t, a| construct_typed(i, TypedKind::Uint8, t, a),
            TypedKind::Uint8Clamped => |i, t, a| construct_typed(i, TypedKind::Uint8Clamped, t, a),
            TypedKind::Int16 => |i, t, a| construct_typed(i, TypedKind::Int16, t, a),
            TypedKind::Uint16 => |i, t, a| construct_typed(i, TypedKind::Uint16, t, a),
            TypedKind::Int32 => |i, t, a| construct_typed(i, TypedKind::Int32, t, a),
            TypedKind::Uint32 => |i, t, a| construct_typed(i, TypedKind::Uint32, t, a),
            TypedKind::Float32 => |i, t, a| construct_typed(i, TypedKind::Float32, t, a),
            TypedKind::Float64 => |i, t, a| construct_typed(i, TypedKind::Float64, t, a),
            TypedKind::BigInt64 => |i, t, a| construct_typed(i, TypedKind::BigInt64, t, a),
            _ => |i, t, a| construct_typed(i, TypedKind::BigUint64, t, a),
        };
        let ctor = super::constructor(interp, kind.name(), 3, f, &proto);
        ctor.borrow_mut().proto = Some(ta.clone());
        constant(&ctor, "BYTES_PER_ELEMENT", Value::Number(kind.size() as f64));
        constant(&proto, "BYTES_PER_ELEMENT", Value::Number(kind.size() as f64));
    }

    // DataView.
    let proto = interp.protos.data_view.clone();
    super::constructor(
        interp,
        "DataView",
        1,
        |i, this, a| {
            if i.new_target.is_undefined() {
                return i.type_error("Constructor DataView requires 'new'");
            }
            let Some(data) = buffer_data(i, &arg(a, 0)) else { return i.type_error("First argument to DataView constructor must be an ArrayBuffer") };
            let total = data.borrow().len();
            let offset = i.to_integer(&arg(a, 1))?;
            if offset < 0.0 || offset as usize > total {
                return i.throw("RangeError", alloc::format!("Start offset {} is outside the bounds of the buffer", crate::number::to_string(offset)));
            }
            let offset = offset as usize;
            let length = match arg(a, 2) {
                Value::Undefined => total - offset,
                v => i.to_integer(&v)? as usize,
            };
            if offset + length > total {
                return i.throw("RangeError", alloc::format!("Invalid DataView length {length}"));
            }
            let Value::Object(buffer) = arg(a, 0) else { unreachable!() };
            if let Value::Object(o) = this {
                o.borrow_mut().kind = Kind::Typed(Box::new(TypedData { buffer, data, offset, length, kind: TypedKind::DataView }));
            }
            Ok(this.clone())
        },
        &proto,
    );
    getter(interp, &proto, "buffer", |i, this, _| Ok(Value::Object(data_view(i, this)?.buffer)));
    getter(interp, &proto, "byteLength", |i, this, _| Ok(Value::Number(data_view(i, this)?.length as f64)));
    getter(interp, &proto, "byteOffset", |i, this, _| Ok(Value::Number(data_view(i, this)?.offset as f64)));
    proto.define_key(PropKey::Sym(interp.sym.to_string_tag.clone()), Value::str("DataView"), shape::CONFIGURABLE);
    macro_rules! accessors {
        ($get:expr, $set:expr, $kind:expr) => {
            method(interp, &proto, $get, 1, |i, this, a| view_get(i, this, a, $kind));
            method(interp, &proto, $set, 2, |i, this, a| view_set(i, this, a, $kind));
        };
    }
    accessors!("getInt8", "setInt8", TypedKind::Int8);
    accessors!("getUint8", "setUint8", TypedKind::Uint8);
    accessors!("getInt16", "setInt16", TypedKind::Int16);
    accessors!("getUint16", "setUint16", TypedKind::Uint16);
    accessors!("getInt32", "setInt32", TypedKind::Int32);
    accessors!("getUint32", "setUint32", TypedKind::Uint32);
    accessors!("getFloat32", "setFloat32", TypedKind::Float32);
    accessors!("getFloat64", "setFloat64", TypedKind::Float64);
    accessors!("getBigInt64", "setBigInt64", TypedKind::BigInt64);
    accessors!("getBigUint64", "setBigUint64", TypedKind::BigUint64);
    let _ = method_sym;
}
