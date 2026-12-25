//! Running AML: reading its bytes, defining what tables define, and doing
//! what methods say.

use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use crate::name::{self, Name, child, resolve};
use crate::object::{Field, FieldKind, Method, Object, Ref, Region, shared};
use crate::{Error, Handler, Interpreter, Space};

type Result<T> = core::result::Result<T, Error>;

/// The lowest the stack went while running AML (tests measure it).
#[cfg(test)]
pub static DEEPEST: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(usize::MAX);

/// How deep methods may call methods (the kernel's stack is small).
const DEPTH: u32 = 24;
/// How many times one `While` may go round.
const LOOPS: u32 = 100_000;

/// Reads AML's bytes (a whole table, shared with the methods defined in
/// it).
#[derive(Clone)]
struct Cursor {
    b: Rc<[u8]>,
    at: usize,
    /// Where the block being run ends (an `Else` past it isn't ours).
    end: usize,
}

impl Cursor {
    fn byte(&mut self) -> Result<u8> {
        let byte = *self.b.get(self.at).ok_or(Error::Parse(self.at))?;
        self.at += 1;
        Ok(byte)
    }

    fn peek(&self) -> Result<u8> {
        self.b.get(self.at).copied().ok_or(Error::Parse(self.at))
    }

    fn peek_at(&self, ahead: usize) -> Option<u8> {
        self.b.get(self.at + ahead).copied()
    }

    fn number(&mut self, bytes: usize) -> Result<u64> {
        let mut value = 0u64;
        for i in 0..bytes {
            value |= (self.byte()? as u64) << (8 * i);
        }
        Ok(value)
    }

    /// A PkgLength: its value.
    fn length(&mut self) -> Result<usize> {
        let lead = self.byte()?;
        let extra = (lead >> 6) as usize;
        if extra == 0 {
            return Ok((lead & 0x3F) as usize);
        }
        let mut length = (lead & 0x0F) as usize;
        for i in 0..extra {
            length |= (self.byte()? as usize) << (4 + 8 * i);
        }
        Ok(length)
    }

    /// A PkgLength: where what it measures ends (it counts itself).
    fn package_end(&mut self) -> Result<usize> {
        let start = self.at;
        let end = start + self.length()?;
        if end > self.b.len() || end < self.at {
            return Err(Error::Parse(start));
        }
        Ok(end)
    }

    fn seg(&mut self) -> Result<[u8; 4]> {
        let at = self.at;
        let seg = [self.byte()?, self.byte()?, self.byte()?, self.byte()?];
        let lead_ok = seg[0] == b'_' || seg[0].is_ascii_uppercase();
        if !lead_ok || !seg[1..].iter().all(|&c| c == b'_' || c.is_ascii_uppercase() || c.is_ascii_digit()) {
            return Err(Error::Parse(at));
        }
        Ok(seg)
    }

    fn name(&mut self) -> Result<Name> {
        let mut name = Name::default();
        if self.peek()? == b'\\' {
            name.root = true;
            self.at += 1;
        } else {
            while self.peek()? == b'^' {
                name.up += 1;
                self.at += 1;
            }
        }
        match self.peek()? {
            0x00 => self.at += 1,
            0x2E => {
                self.at += 1;
                name.segs.push(self.seg()?);
                name.segs.push(self.seg()?);
            }
            0x2F => {
                self.at += 1;
                let count = self.byte()?;
                for _ in 0..count {
                    name.segs.push(self.seg()?);
                }
            }
            _ => name.segs.push(self.seg()?),
        }
        Ok(name)
    }

    fn string(&mut self) -> Result<String> {
        let start = self.at;
        while self.byte()? != 0 {}
        Ok(String::from_utf8_lossy(&self.b[start..self.at - 1]).into_owned())
    }
}

/// What running a term came to.
enum Outcome {
    Value(Object),
    Return(Object),
    Break,
    Continue,
}

const NOTHING: Outcome = Outcome::Value(Object::Uninitialized);

/// Where a result goes.
enum Target {
    None,
    Local(usize),
    Arg(usize),
    Debug,
    Named(String),
    Ref(Ref),
    /// A name that isn't in the namespace (only `CondRefOf` accepts one).
    Missing(String),
}

/// A method's state while it runs, or a table's while it loads.
struct Frame {
    scope: String,
    args: [Object; 7],
    locals: [Object; 8],
    wide: bool,
    /// Loading a table: a part that fails is skipped, not the whole.
    loading: bool,
}

impl Frame {
    fn new(scope: String, wide: bool, loading: bool) -> Self {
        Frame {
            scope,
            args: core::array::from_fn(|_| Object::Uninitialized),
            locals: core::array::from_fn(|_| Object::Uninitialized),
            wide,
            loading,
        }
    }

    fn ones(&self) -> u64 {
        if self.wide { u64::MAX } else { 0xFFFF_FFFF }
    }

    fn mask(&self, value: u64) -> u64 {
        value & self.ones()
    }

    fn truth(&self, yes: bool) -> Object {
        Object::Integer(if yes { self.ones() } else { 0 })
    }
}

pub struct Run<'a> {
    ns: &'a mut Interpreter,
    hw: &'a mut dyn Handler,
    steps: u64,
    depth: u32,
    /// Where the stack was when this started: running AML may take no more
    /// than the interpreter's limit below it.
    stack_base: usize,
}

/// Where the stack is now.
#[inline(always)]
fn stack_here() -> usize {
    let here = 0u8;
    core::hint::black_box(&here) as *const u8 as usize
}

impl<'a> Run<'a> {
    pub fn new(ns: &'a mut Interpreter, hw: &'a mut dyn Handler, steps: u64) -> Self {
        Run { ns, hw, steps, depth: 0, stack_base: stack_here() }
    }

    pub fn load(&mut self, code: Rc<[u8]>, wide: bool) -> Result<()> {
        let end = code.len();
        let mut cursor = Cursor { b: code, at: 36, end };
        let mut frame = Frame::new(String::from(name::ROOT), wide, true);
        self.block(&mut cursor, end, &mut frame)?;
        Ok(())
    }

    pub fn evaluate(&mut self, path: &str, args: Vec<Object>) -> Result<Object> {
        let object = self.ns.objects.get(path).cloned().ok_or_else(|| Error::NotFound(path.to_string()))?;
        match object {
            Object::Method(_) | Object::Osi => self.call(path, args),
            _ => self.read_path(path),
        }
    }

    pub fn store_at(&mut self, path: &str, value: Object) -> Result<()> {
        let mut frame = Frame::new(String::from(name::ROOT), true, false);
        self.store_named(path, value, &mut frame)
    }

    fn step(&mut self) -> Result<()> {
        if self.steps == 0 {
            return Err(Error::TooLong);
        }
        self.steps -= 1;
        if self.stack_base.saturating_sub(stack_here()) > self.ns.stack_limit {
            return Err(Error::TooDeep);
        }
        Ok(())
    }

    // Names.

    fn lookup(&self, scope: &str, name: &Name) -> Option<String> {
        if name.segs.is_empty() {
            return None;
        }
        if !name.searched() {
            let path = resolve(scope, name)?;
            return self.ns.objects.contains_key(&path).then_some(path);
        }
        let mut at = Some(scope);
        while let Some(scope) = at {
            let path = child(scope, &name.segs[0]);
            if self.ns.objects.contains_key(&path) {
                return Some(path);
            }
            at = name::parent(scope);
        }
        None
    }

    fn define(&mut self, path: String, object: Object) {
        self.ns.objects.insert(path, object);
    }

    fn name_text(name: &Name) -> String {
        let mut text = String::new();
        if name.root {
            text.push('\\');
        }
        for _ in 0..name.up {
            text.push('^');
        }
        for (i, seg) in name.segs.iter().enumerate() {
            if i > 0 {
                text.push('.');
            }
            text.push_str(core::str::from_utf8(seg).unwrap_or("????"));
        }
        text
    }

    // Running.

    /// Runs terms until `end`.
    fn block(&mut self, c: &mut Cursor, end: usize, f: &mut Frame) -> Result<Outcome> {
        let outer = core::mem::replace(&mut c.end, end);
        let result = self.terms(c, end, f);
        c.end = outer;
        result
    }

    fn terms(&mut self, c: &mut Cursor, end: usize, f: &mut Frame) -> Result<Outcome> {
        while c.at < end {
            let start = c.at;
            // Loading, a term that fails is skipped: where it ends is
            // found first by reading it without doing it.
            let term_end = if f.loading {
                let mut ahead = c.clone();
                self.skip(&mut ahead, &f.scope).ok().map(|()| ahead.at)
            } else {
                None
            };
            match self.op(c, f) {
                Ok(Outcome::Value(_)) => {}
                Ok(other) => return Ok(other),
                Err(error) if f.loading => {
                    let problem = format!("{} (at {start:#x}): {error}", f.scope);
                    self.ns.problems.push(problem);
                    c.at = term_end.filter(|&e| e > start && e <= end).unwrap_or(end);
                }
                Err(error) => return Err(error),
            }
            if c.at > end {
                return Err(Error::Parse(start));
            }
        }
        Ok(NOTHING)
    }

    fn call(&mut self, path: &str, args: Vec<Object>) -> Result<Object> {
        let method = match self.ns.objects.get(path) {
            Some(Object::Method(method)) => method.clone(),
            Some(Object::Osi) => return Ok(self.osi(args.first())),
            _ => return Err(Error::NotFound(path.to_string())),
        };
        if self.depth >= DEPTH {
            return Err(Error::TooDeep);
        }
        let Method { code, start, end, wide, .. } = method;
        let mut cursor = Cursor { b: code, at: start, end };
        let mut frame = Frame::new(path.to_string(), wide, false);
        for (slot, arg) in frame.args.iter_mut().zip(args) {
            *slot = arg;
        }
        self.depth += 1;
        let outcome = self.block(&mut cursor, end, &mut frame);
        self.depth -= 1;
        Ok(match outcome? {
            Outcome::Return(value) => value,
            _ => Object::Integer(0),
        })
    }

    /// `_OSI`: which interfaces the operating system has. Windows', as far
    /// as firmware asks, and a few features.
    fn osi(&self, arg: Option<&Object>) -> Object {
        let yes = match arg {
            Some(Object::String(text)) => {
                text.starts_with("Windows 20")
                    || matches!(text.as_str(), "Module Device" | "Processor Device" | "3.0 _SCP Extensions" | "Processor Aggregator Device")
            }
            _ => false,
        };
        Object::Integer(if yes { u64::MAX } else { 0 })
    }

    /// Evaluates a TermArg.
    fn arg(&mut self, c: &mut Cursor, f: &mut Frame) -> Result<Object> {
        let at = c.at;
        match self.op(c, f)? {
            Outcome::Value(value) => Ok(value),
            _ => Err(Error::Parse(at)),
        }
    }

    fn int_arg(&mut self, c: &mut Cursor, f: &mut Frame) -> Result<u64> {
        let value = self.arg(c, f)?;
        self.integer(value, f)
    }

    /// One term: a definition, a statement or an expression. The common
    /// ones are done here, the rest in `other_op`: this runs once for every
    /// level of nesting, so the less of the stack it takes, the deeper AML
    /// can go on the kernel's small stacks.
    fn op(&mut self, c: &mut Cursor, f: &mut Frame) -> Result<Outcome> {
        self.step()?;
        #[cfg(test)]
        {
            let here = 0u8;
            DEEPEST.fetch_min(&here as *const u8 as usize, core::sync::atomic::Ordering::Relaxed);
        }
        let start = c.at;
        let op = c.byte()?;
        let value = match op {
            0x00 => Object::Integer(0),
            0x01 => Object::Integer(1),
            0xFF => Object::Integer(f.ones()),
            0x0A => Object::Integer(c.number(1)?),
            0x0B => Object::Integer(c.number(2)?),
            0x0C => Object::Integer(c.number(4)?),
            0x0E => Object::Integer(c.number(8)?),
            0x60..=0x67 => f.locals[(op - 0x60) as usize].clone(),
            0x68..=0x6E => f.args[(op - 0x68) as usize].clone(),
            0x72 | 0x74 | 0x77 | 0x79..=0x7F | 0x85 => self.arithmetic(c, f, operation(op))?,
            0x90..=0x95 => self.logic(op, c, f)?,
            0xA0 => return self.if_else(c, f),
            0xA2 => return self.while_loop(c, f),
            0xA4 => return Ok(Outcome::Return(self.arg(c, f)?)),
            0xA5 => return Ok(Outcome::Break),
            0x9F => return Ok(Outcome::Continue),
            byte if name::starts_name(byte) => {
                c.at = start;
                return self.name_term(c, f).map(Outcome::Value);
            }
            _ => {
                c.at = start;
                return self.other_op(c, f);
            }
        };
        Ok(Outcome::Value(value))
    }

    /// `LAnd`, `LOr`, `LNot`, `LEqual`, `LGreater` and `LLess`.
    fn logic(&mut self, op: u8, c: &mut Cursor, f: &mut Frame) -> Result<Object> {
        Ok(match op {
            0x90 | 0x91 => {
                let a = self.int_arg(c, f)? != 0;
                let b = self.int_arg(c, f)? != 0;
                f.truth(if op == 0x90 { a && b } else { a || b })
            }
            0x92 => {
                let value = self.int_arg(c, f)?;
                f.truth(value == 0)
            }
            _ => {
                let a = self.arg(c, f)?;
                let b = self.arg(c, f)?;
                let order = self.compare(a, b, f)?;
                f.truth(match op {
                    0x93 => order == core::cmp::Ordering::Equal,
                    0x94 => order == core::cmp::Ordering::Greater,
                    _ => order == core::cmp::Ordering::Less,
                })
            }
        })
    }

    /// Every other term.
    #[inline(never)]
    fn other_op(&mut self, c: &mut Cursor, f: &mut Frame) -> Result<Outcome> {
        let start = c.at;
        let op = c.byte()?;
        let value = match op {
            0x0D => Object::String(c.string()?),
            0x06 => {
                let source = c.name()?;
                let alias = c.name()?;
                let source = self.lookup(&f.scope, &source).or_else(|| resolve(&f.scope, &source)).ok_or(Error::Parse(start))?;
                let path = resolve(&f.scope, &alias).ok_or(Error::Parse(start))?;
                self.define(path, Object::Alias(source));
                Object::Uninitialized
            }
            0x08 => {
                let name = c.name()?;
                let path = resolve(&f.scope, &name).ok_or(Error::Parse(start))?;
                let value = self.data(c, f)?;
                self.define(path, value.copy());
                Object::Uninitialized
            }
            0x10 => {
                let end = c.package_end()?;
                let name = c.name()?;
                let path = self.lookup(&f.scope, &name).or_else(|| resolve(&f.scope, &name)).ok_or(Error::Parse(start))?;
                self.ns.objects.entry(path.clone()).or_insert(Object::Scope);
                self.within(c, end, f, path)?;
                Object::Uninitialized
            }
            0x11 => {
                let end = c.package_end()?;
                let size = self.int_arg(c, f)? as usize;
                let given = c.b.get(c.at..end).ok_or(Error::Parse(start))?;
                let mut bytes = vec![0u8; size.max(given.len())];
                bytes[..given.len()].copy_from_slice(given);
                c.at = end;
                Object::Buffer(shared(bytes))
            }
            0x12 | 0x13 => {
                let end = c.package_end()?;
                let count = if op == 0x12 { c.byte()? as usize } else { self.int_arg(c, f)? as usize };
                let mut items = Vec::new();
                while c.at < end {
                    let item = if name::starts_name(c.peek()?) {
                        let name = c.name()?;
                        let path = self.lookup(&f.scope, &name).or_else(|| resolve(&f.scope, &name)).unwrap_or_default();
                        Object::Name(path)
                    } else {
                        self.data(c, f)?
                    };
                    items.push(item);
                }
                c.at = end;
                while items.len() < count.min(4096) {
                    items.push(Object::Uninitialized);
                }
                Object::Package(shared(items))
            }
            0x14 => {
                let end = c.package_end()?;
                let name = c.name()?;
                let flags = c.byte()?;
                let path = resolve(&f.scope, &name).ok_or(Error::Parse(start))?;
                let code = c.b.clone();
                self.define(path, Object::Method(Method { code, start: c.at, end, args: flags & 7, wide: f.wide }));
                c.at = end;
                Object::Uninitialized
            }
            0x15 => {
                let name = c.name()?;
                let kind = c.byte()?;
                let args = c.byte()?;
                if kind == 8
                    && let Some(path) = resolve(&f.scope, &name)
                {
                    self.ns.externals.insert(path, args & 7);
                }
                Object::Uninitialized
            }
            0x5B => return self.extended(c, f, start),
            0x70 => {
                let value = self.arg(c, f)?;
                let target = self.target(c, f)?;
                self.store(&target, value.clone(), f)?;
                value
            }
            0x71 => {
                let target = self.target(c, f)?;
                Object::Reference(self.reference(target)?)
            }
            0x73 => {
                let a = self.arg(c, f)?;
                let b = self.arg(c, f)?;
                let target = self.target(c, f)?;
                let result = self.concatenate(a, b, f)?;
                self.store(&target, result.clone(), f)?;
                result
            }
            0x75 | 0x76 => {
                let target = self.target(c, f)?;
                let value = self.read_target(&target, f)?;
                let value = self.integer(value, f)?;
                let value = f.mask(if op == 0x75 { value.wrapping_add(1) } else { value.wrapping_sub(1) });
                self.store(&target, Object::Integer(value), f)?;
                Object::Integer(value)
            }
            0x78 => {
                let dividend = self.int_arg(c, f)?;
                let divisor = self.int_arg(c, f)?;
                let remainder = self.target(c, f)?;
                let quotient = self.target(c, f)?;
                if divisor == 0 {
                    return Err(Error::DivideByZero);
                }
                self.store(&remainder, Object::Integer(dividend % divisor), f)?;
                self.store(&quotient, Object::Integer(dividend / divisor), f)?;
                Object::Integer(dividend / divisor)
            }
            0x80 | 0x81 | 0x82 => {
                let value = self.int_arg(c, f)?;
                let target = self.target(c, f)?;
                let result = match op {
                    0x80 => f.mask(!value),
                    0x81 => 64 - value.leading_zeros() as u64,
                    _ => {
                        if value == 0 { 0 } else { value.trailing_zeros() as u64 + 1 }
                    }
                };
                self.store(&target, Object::Integer(result), f)?;
                Object::Integer(result)
            }
            0x83 => {
                let value = self.arg(c, f)?;
                match value {
                    Object::Reference(reference) => self.read_ref(&reference)?,
                    Object::String(text) => {
                        let path = name::normalize(&text);
                        self.read_path(&path)?
                    }
                    other => other,
                }
            }
            0x84 => {
                let a = self.arg(c, f)?;
                let b = self.arg(c, f)?;
                let target = self.target(c, f)?;
                let mut bytes = self.buffer(a, f)?;
                let b = self.buffer(b, f)?;
                let strip = |bytes: &mut Vec<u8>| {
                    if bytes.len() >= 2 && bytes[bytes.len() - 2] == 0x79 {
                        bytes.truncate(bytes.len() - 2);
                    }
                };
                strip(&mut bytes);
                let mut b = b;
                strip(&mut b);
                bytes.extend_from_slice(&b);
                bytes.extend_from_slice(&[0x79, 0x00]);
                let result = Object::Buffer(shared(bytes));
                self.store(&target, result.clone(), f)?;
                result
            }
            0x86 => {
                let target = self.target(c, f)?;
                let value = self.int_arg(c, f)?;
                let path = match target {
                    Target::Named(path) | Target::Ref(Ref::Named(path)) => path,
                    _ => String::new(),
                };
                self.hw.notify(&path, value);
                Object::Uninitialized
            }
            0x87 => {
                let target = self.target(c, f)?;
                let value = self.read_target(&target, f)?;
                let size = match self.dereferenced(value)? {
                    Object::String(text) => text.len(),
                    Object::Buffer(bytes) => bytes.borrow().len(),
                    Object::Package(items) => items.borrow().len(),
                    _ => return Err(Error::Type("SizeOf")),
                };
                Object::Integer(size as u64)
            }
            0x88 => {
                let source = self.arg(c, f)?;
                let index = self.int_arg(c, f)? as usize;
                let target = self.target(c, f)?;
                let reference = match self.dereferenced(source)? {
                    Object::Package(items) => {
                        if index >= items.borrow().len() {
                            return Err(Error::Type("Index past a package's end"));
                        }
                        Ref::Element(items, index)
                    }
                    Object::Buffer(bytes) => {
                        if index >= bytes.borrow().len() {
                            return Err(Error::Type("Index past a buffer's end"));
                        }
                        Ref::Byte(bytes, index)
                    }
                    Object::String(text) => {
                        if index >= text.len() {
                            return Err(Error::Type("Index past a string's end"));
                        }
                        Ref::Byte(shared(text.into_bytes()), index)
                    }
                    _ => return Err(Error::Type("Index")),
                };
                let result = Object::Reference(reference);
                self.store(&target, result.clone(), f)?;
                result
            }
            0x89 => {
                let package = self.arg(c, f)?;
                let first_op = c.byte()?;
                let first = self.arg(c, f)?;
                let second_op = c.byte()?;
                let second = self.arg(c, f)?;
                let start_index = self.int_arg(c, f)? as usize;
                let Object::Package(items) = self.dereferenced(package)? else { return Err(Error::Type("Match")) };
                let items = items.borrow().clone();
                let first = self.integer(first, f)?;
                let second = self.integer(second, f)?;
                let test = |op: u8, item: u64, against: u64| match op {
                    0 => true,
                    1 => item == against,
                    2 => item <= against,
                    3 => item < against,
                    4 => item >= against,
                    5 => item > against,
                    _ => false,
                };
                let mut found = f.ones();
                for (i, item) in items.into_iter().enumerate().skip(start_index) {
                    let Ok(item) = self.integer(item, f) else { continue };
                    if test(first_op, item, first) && test(second_op, item, second) {
                        found = i as u64;
                        break;
                    }
                }
                Object::Integer(found)
            }
            0x8A..=0x8D | 0x8F => {
                let source = self.arg(c, f)?;
                let index = self.int_arg(c, f)?;
                let name = c.name()?;
                let (bit, bits) = match op {
                    0x8A => (index * 8, 32),
                    0x8B => (index * 8, 16),
                    0x8C => (index * 8, 8),
                    0x8D => (index, 1),
                    _ => (index * 8, 64),
                };
                self.buffer_field(source, bit, bits, &name, f)?;
                Object::Uninitialized
            }
            0x8E => {
                let target = self.target(c, f)?;
                let kind = match &target {
                    Target::Named(path) => self.ns.objects.get(path).map_or(0, |o| o.kind()),
                    Target::Missing(_) | Target::None => 0,
                    Target::Debug => 16,
                    _ => self.read_target(&target, f)?.kind(),
                };
                Object::Integer(kind)
            }
            0x96 => {
                let value = self.arg(c, f)?;
                let target = self.target(c, f)?;
                let result = Object::Buffer(shared(self.buffer(value, f)?));
                self.store(&target, result.clone(), f)?;
                result
            }
            0x97 | 0x98 => {
                let value = self.arg(c, f)?;
                let target = self.target(c, f)?;
                let decimal = op == 0x97;
                let text = match self.dereferenced(value)? {
                    Object::Integer(v) => {
                        if decimal { format!("{v}") } else { format!("{v:X}") }
                    }
                    Object::Buffer(bytes) => {
                        let parts: Vec<String> =
                            bytes.borrow().iter().map(|b| if decimal { format!("{b}") } else { format!("0x{b:02X}") }).collect();
                        parts.join(",")
                    }
                    Object::String(text) => text,
                    _ => return Err(Error::Type("ToString")),
                };
                let result = Object::String(text);
                self.store(&target, result.clone(), f)?;
                result
            }
            0x99 => {
                let value = self.arg(c, f)?;
                let target = self.target(c, f)?;
                let result = match self.dereferenced(value)? {
                    Object::String(text) => {
                        let text = text.trim();
                        let parsed = match text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
                            Some(hex) => u64::from_str_radix(hex, 16),
                            None => text.parse(),
                        };
                        f.mask(parsed.unwrap_or(0))
                    }
                    other => self.integer(other, f)?,
                };
                self.store(&target, Object::Integer(result), f)?;
                Object::Integer(result)
            }
            0x9C => {
                let value = self.arg(c, f)?;
                let length = self.int_arg(c, f)? as usize;
                let target = self.target(c, f)?;
                let bytes = self.buffer(value, f)?;
                let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len()).min(length);
                let result = Object::String(String::from_utf8_lossy(&bytes[..end]).into_owned());
                self.store(&target, result.clone(), f)?;
                result
            }
            0x9D => {
                let value = self.arg(c, f)?;
                let target = self.target(c, f)?;
                match &target {
                    Target::Named(path) => self.define(path.clone(), value.copy()),
                    _ => self.store(&target, value.clone(), f)?,
                }
                value
            }
            0x9E => {
                let value = self.arg(c, f)?;
                let index = self.int_arg(c, f)? as usize;
                let length = self.int_arg(c, f)? as usize;
                let target = self.target(c, f)?;
                let result = match self.dereferenced(value)? {
                    Object::String(text) => {
                        let bytes = text.as_bytes();
                        let start = index.min(bytes.len());
                        let end = start.saturating_add(length).min(bytes.len());
                        Object::String(String::from_utf8_lossy(&bytes[start..end]).into_owned())
                    }
                    other => {
                        let bytes = self.buffer(other, f)?;
                        let start = index.min(bytes.len());
                        let end = start.saturating_add(length).min(bytes.len());
                        Object::Buffer(shared(bytes[start..end].to_vec()))
                    }
                };
                self.store(&target, result.clone(), f)?;
                result
            }
            0xA1 => {
                // An Else whose If was already dealt with.
                let end = c.package_end()?;
                c.at = end;
                Object::Uninitialized
            }
            0xA3 | 0xCC => Object::Uninitialized,
            _ => return Err(Error::Parse(start)),
        };
        Ok(Outcome::Value(value))
    }

    #[inline(never)]
    fn extended(&mut self, c: &mut Cursor, f: &mut Frame, start: usize) -> Result<Outcome> {
        let op = c.byte()?;
        let value = match op {
            0x01 => {
                let name = c.name()?;
                c.byte()?;
                let path = resolve(&f.scope, &name).ok_or(Error::Parse(start))?;
                self.define(path, Object::Mutex);
                Object::Uninitialized
            }
            0x02 => {
                let name = c.name()?;
                let path = resolve(&f.scope, &name).ok_or(Error::Parse(start))?;
                self.define(path, Object::Event);
                Object::Uninitialized
            }
            0x12 => {
                let source = self.target(c, f)?;
                let target = self.target(c, f)?;
                match source {
                    Target::Missing(_) | Target::None => Object::Integer(0),
                    source => {
                        let reference = self.reference(source)?;
                        self.store(&target, Object::Reference(reference), f)?;
                        Object::Integer(f.ones())
                    }
                }
            }
            0x13 => {
                let source = self.arg(c, f)?;
                let bit = self.int_arg(c, f)?;
                let bits = self.int_arg(c, f)?;
                let name = c.name()?;
                self.buffer_field(source, bit, bits, &name, f)?;
                Object::Uninitialized
            }
            0x1F => {
                for _ in 0..6 {
                    self.arg(c, f)?;
                }
                return Err(Error::Unsupported("LoadTable"));
            }
            0x20 => {
                c.name()?;
                self.target(c, f)?;
                return Err(Error::Unsupported("Load"));
            }
            0x21 => {
                let us = self.int_arg(c, f)?;
                self.hw.stall(us.min(1000));
                Object::Uninitialized
            }
            0x22 => {
                let ms = self.int_arg(c, f)?;
                self.hw.sleep(ms.min(2000));
                Object::Uninitialized
            }
            0x23 => {
                self.target(c, f)?;
                c.number(2)?;
                // Nothing else runs AML, so it's always got straight away.
                Object::Integer(0)
            }
            0x24 | 0x26 | 0x27 => {
                self.target(c, f)?;
                Object::Uninitialized
            }
            0x25 => {
                self.target(c, f)?;
                self.arg(c, f)?;
                Object::Integer(0)
            }
            0x28 | 0x29 => {
                let value = self.int_arg(c, f)?;
                let target = self.target(c, f)?;
                let result = if op == 0x28 { from_bcd(value) } else { to_bcd(value) };
                self.store(&target, Object::Integer(result), f)?;
                Object::Integer(result)
            }
            0x2A => {
                self.target(c, f)?;
                return Err(Error::Unsupported("Unload"));
            }
            0x30 => Object::Integer(2),
            0x31 => Object::Uninitialized,
            0x32 => {
                c.byte()?;
                c.number(4)?;
                self.arg(c, f)?;
                return Err(Error::Fatal);
            }
            0x33 => Object::Integer(self.hw.timer()),
            0x80 => {
                let name = c.name()?;
                let space = c.byte()?;
                let offset = self.int_arg(c, f)?;
                self.int_arg(c, f)?;
                let path = resolve(&f.scope, &name).ok_or(Error::Parse(start))?;
                let region = Region { space, offset, scope: f.scope.clone() };
                self.define(path, Object::Region(Rc::new(region)));
                Object::Uninitialized
            }
            0x81 | 0x86 | 0x87 => {
                let end = c.package_end()?;
                let kind = match op {
                    0x81 => {
                        let region = c.name()?;
                        FieldKind::Region(self.lookup(&f.scope, &region).ok_or_else(|| Error::NotFound(Self::name_text(&region)))?)
                    }
                    0x86 => {
                        let index = c.name()?;
                        let data = c.name()?;
                        FieldKind::Index {
                            index: self.lookup(&f.scope, &index).ok_or_else(|| Error::NotFound(Self::name_text(&index)))?,
                            data: self.lookup(&f.scope, &data).ok_or_else(|| Error::NotFound(Self::name_text(&data)))?,
                        }
                    }
                    _ => {
                        let region = c.name()?;
                        let bank = c.name()?;
                        let region = self.lookup(&f.scope, &region).ok_or_else(|| Error::NotFound(Self::name_text(&region)))?;
                        let bank = self.lookup(&f.scope, &bank).ok_or_else(|| Error::NotFound(Self::name_text(&bank)))?;
                        let value = self.int_arg(c, f)?;
                        FieldKind::Bank { region, bank, value }
                    }
                };
                let flags = c.byte()?;
                self.field_list(c, end, f, Rc::new(kind), flags)?;
                Object::Uninitialized
            }
            0x82 | 0x85 => {
                let end = c.package_end()?;
                let name = c.name()?;
                let path = resolve(&f.scope, &name).ok_or(Error::Parse(start))?;
                self.define(path.clone(), if op == 0x82 { Object::Device } else { Object::ThermalZone });
                self.within(c, end, f, path)?;
                Object::Uninitialized
            }
            0x83 => {
                let end = c.package_end()?;
                let name = c.name()?;
                c.byte()?;
                c.number(4)?;
                c.byte()?;
                let path = resolve(&f.scope, &name).ok_or(Error::Parse(start))?;
                self.define(path.clone(), Object::Processor);
                self.within(c, end, f, path)?;
                Object::Uninitialized
            }
            0x84 => {
                let end = c.package_end()?;
                let name = c.name()?;
                c.byte()?;
                c.number(2)?;
                let path = resolve(&f.scope, &name).ok_or(Error::Parse(start))?;
                self.define(path.clone(), Object::PowerResource);
                self.within(c, end, f, path)?;
                Object::Uninitialized
            }
            0x88 => {
                let name = c.name()?;
                self.arg(c, f)?;
                self.arg(c, f)?;
                self.arg(c, f)?;
                let path = resolve(&f.scope, &name).ok_or(Error::Parse(start))?;
                let region = Region { space: 0xFE, offset: 0, scope: f.scope.clone() };
                self.define(path, Object::Region(Rc::new(region)));
                Object::Uninitialized
            }
            _ => return Err(Error::Parse(start)),
        };
        Ok(Outcome::Value(value))
    }

    /// Reads past one term without doing it.
    fn skip(&self, c: &mut Cursor, scope: &str) -> Result<()> {
        let start = c.at;
        let op = c.byte()?;
        match op {
            0x00 | 0x01 | 0xFF | 0x60..=0x6E | 0x9F | 0xA3 | 0xA5 | 0xCC => {}
            0x0A => c.at += 1,
            0x0B => c.at += 2,
            0x0C => c.at += 4,
            0x0E => c.at += 8,
            0x0D => {
                c.string()?;
            }
            0x10..=0x14 | 0xA0..=0xA2 => c.at = c.package_end()?,
            0x06 => {
                c.name()?;
                c.name()?;
            }
            0x08 => {
                c.name()?;
                self.skip(c, scope)?;
            }
            0x15 => {
                c.name()?;
                c.at += 2;
            }
            0x70 => self.skip_args(c, scope, 1, 1)?,
            0x71 | 0x75 | 0x76 | 0x87 | 0x8E => self.skip_target(c, scope)?,
            0x72..=0x74 | 0x77 | 0x79..=0x7F | 0x84 | 0x85 | 0x88 => self.skip_args(c, scope, 2, 1)?,
            0x78 => self.skip_args(c, scope, 2, 2)?,
            0x80..=0x82 | 0x96..=0x99 => self.skip_args(c, scope, 1, 1)?,
            0x83 | 0x92 | 0xA4 => self.skip(c, scope)?,
            0x86 => {
                self.skip_target(c, scope)?;
                self.skip(c, scope)?;
            }
            0x89 => {
                self.skip(c, scope)?;
                c.at += 1;
                self.skip(c, scope)?;
                c.at += 1;
                self.skip(c, scope)?;
                self.skip(c, scope)?;
            }
            0x8A..=0x8D | 0x8F => {
                self.skip_args(c, scope, 2, 0)?;
                c.name()?;
            }
            0x90 | 0x91 | 0x93..=0x95 => self.skip_args(c, scope, 2, 0)?,
            0x9C => self.skip_args(c, scope, 2, 1)?,
            0x9D => {
                self.skip(c, scope)?;
                self.skip_target(c, scope)?;
            }
            0x9E => self.skip_args(c, scope, 3, 1)?,
            0x5B => match c.byte()? {
                0x01 => {
                    c.name()?;
                    c.at += 1;
                }
                0x02 => {
                    c.name()?;
                }
                0x12 => {
                    self.skip_target(c, scope)?;
                    self.skip_target(c, scope)?;
                }
                0x13 => {
                    self.skip_args(c, scope, 3, 0)?;
                    c.name()?;
                }
                0x1F => self.skip_args(c, scope, 6, 0)?,
                0x20 => {
                    c.name()?;
                    self.skip_target(c, scope)?;
                }
                0x21 | 0x22 => self.skip(c, scope)?,
                0x23 => {
                    self.skip_target(c, scope)?;
                    c.at += 2;
                }
                0x24 | 0x26 | 0x27 | 0x2A => self.skip_target(c, scope)?,
                0x25 => {
                    self.skip_target(c, scope)?;
                    self.skip(c, scope)?;
                }
                0x28 | 0x29 => self.skip_args(c, scope, 1, 1)?,
                0x30 | 0x31 | 0x33 => {}
                0x32 => {
                    c.at += 5;
                    self.skip(c, scope)?;
                }
                0x80 => {
                    c.name()?;
                    c.at += 1;
                    self.skip_args(c, scope, 2, 0)?;
                }
                0x81..=0x87 => c.at = c.package_end()?,
                0x88 => {
                    c.name()?;
                    self.skip_args(c, scope, 3, 0)?;
                }
                _ => return Err(Error::Parse(start)),
            },
            byte if name::starts_name(byte) => {
                c.at = start;
                let name = c.name()?;
                let args = match self.lookup(scope, &name).and_then(|p| self.ns.objects.get(&p)) {
                    Some(Object::Method(method)) => method.args,
                    Some(Object::Osi) => 1,
                    _ => resolve(scope, &name).and_then(|p| self.ns.externals.get(&p).copied()).unwrap_or(0),
                };
                self.skip_args(c, scope, args as usize, 0)?;
            }
            _ => return Err(Error::Parse(start)),
        }
        if c.at > c.b.len() {
            return Err(Error::Parse(start));
        }
        Ok(())
    }

    fn skip_args(&self, c: &mut Cursor, scope: &str, args: usize, targets: usize) -> Result<()> {
        for _ in 0..args {
            self.skip(c, scope)?;
        }
        for _ in 0..targets {
            self.skip_target(c, scope)?;
        }
        Ok(())
    }

    fn skip_target(&self, c: &mut Cursor, scope: &str) -> Result<()> {
        match c.peek()? {
            0x00 | 0x60..=0x6E => c.at += 1,
            0x5B if c.peek_at(1) == Some(0x31) => c.at += 2,
            byte if name::starts_name(byte) => {
                c.name()?;
            }
            _ => self.skip(c, scope)?,
        }
        Ok(())
    }

    /// Runs a scope's or device's terms with it as the scope.
    fn within(&mut self, c: &mut Cursor, end: usize, f: &mut Frame, path: String) -> Result<()> {
        let outer = core::mem::replace(&mut f.scope, path);
        let result = self.block(c, end, f);
        f.scope = outer;
        c.at = end;
        match result? {
            Outcome::Value(_) => Ok(()),
            // A Return at a table's top level, say: nothing to return to.
            _ => Ok(()),
        }
    }

    fn field_list(&mut self, c: &mut Cursor, end: usize, f: &mut Frame, kind: Rc<FieldKind>, flags: u8) -> Result<()> {
        let mut bit = 0u64;
        let mut access = flags & 0x0F;
        let update = (flags >> 5) & 3;
        while c.at < end {
            match c.peek()? {
                0x00 => {
                    c.at += 1;
                    bit += c.length()? as u64;
                }
                0x01 => {
                    c.at += 1;
                    access = c.byte()? & 0x0F;
                    c.byte()?;
                }
                0x02 => {
                    c.at += 1;
                    if c.peek()? == 0x11 {
                        c.at += 1;
                        c.at = c.package_end()?;
                    } else {
                        c.name()?;
                    }
                }
                0x03 => {
                    c.at += 1;
                    access = c.byte()? & 0x0F;
                    c.byte()?;
                    c.byte()?;
                }
                _ => {
                    let seg = c.seg()?;
                    let bits = c.length()? as u64;
                    let kind = match &*kind {
                        FieldKind::Region(region) => FieldKind::Region(region.clone()),
                        FieldKind::Index { index, data } => FieldKind::Index { index: index.clone(), data: data.clone() },
                        FieldKind::Bank { region, bank, value } => FieldKind::Bank { region: region.clone(), bank: bank.clone(), value: *value },
                    };
                    let field = Field { kind, bit, bits, access, update };
                    self.define(child(&f.scope, &seg), Object::Field(Rc::new(field)));
                    bit += bits;
                }
            }
        }
        c.at = end;
        Ok(())
    }

    fn buffer_field(&mut self, source: Object, bit: u64, bits: u64, name: &Name, f: &mut Frame) -> Result<()> {
        let buffer = match self.dereferenced(source)? {
            Object::Buffer(buffer) => buffer,
            _ => return Err(Error::Type("a field made over something not a buffer")),
        };
        if bits == 0 || bit + bits > buffer.borrow().len() as u64 * 8 {
            return Err(Error::Type("a field past its buffer's end"));
        }
        let path = resolve(&f.scope, name).ok_or(Error::Parse(0))?;
        self.define(path, Object::BufferField { buffer, bit, bits });
        Ok(())
    }

    fn if_else(&mut self, c: &mut Cursor, f: &mut Frame) -> Result<Outcome> {
        let end = c.package_end()?;
        let yes = self.int_arg(c, f)? != 0;
        if yes {
            let outcome = self.block(c, end, f)?;
            if !matches!(outcome, Outcome::Value(_)) {
                return Ok(outcome);
            }
        }
        c.at = end;
        if c.at < c.end && c.peek()? == 0xA1 {
            c.at += 1;
            let else_end = c.package_end()?;
            if !yes {
                let outcome = self.block(c, else_end, f)?;
                if !matches!(outcome, Outcome::Value(_)) {
                    return Ok(outcome);
                }
            }
            c.at = else_end;
        }
        Ok(NOTHING)
    }

    fn while_loop(&mut self, c: &mut Cursor, f: &mut Frame) -> Result<Outcome> {
        let end = c.package_end()?;
        let body = c.at;
        let mut rounds = 0;
        loop {
            c.at = body;
            if self.int_arg(c, f)? == 0 {
                break;
            }
            rounds += 1;
            if rounds > LOOPS {
                return Err(Error::TooLong);
            }
            match self.block(c, end, f)? {
                Outcome::Break => break,
                Outcome::Return(value) => return Ok(Outcome::Return(value)),
                _ => {}
            }
        }
        c.at = end;
        Ok(NOTHING)
    }

    /// A name used as a term: a method called, or an object read.
    #[inline(never)]
    fn name_term(&mut self, c: &mut Cursor, f: &mut Frame) -> Result<Object> {
        let name = c.name()?;
        let Some(mut path) = self.lookup(&f.scope, &name) else {
            // A method declared External but never loaded: its arguments
            // must still be read past, then it's an error.
            let text = Self::name_text(&name);
            let external = resolve(&f.scope, &name).and_then(|p| self.ns.externals.get(&p).copied()).or_else(|| {
                let seg = name.segs.last()?;
                self.ns.externals.iter().find(|(p, _)| name::last(p).as_bytes() == seg).map(|(_, &args)| args)
            });
            if let Some(args) = external {
                for _ in 0..args {
                    self.arg(c, f)?;
                }
            }
            return Err(Error::NotFound(text));
        };
        for _ in 0..8 {
            match self.ns.objects.get(&path) {
                Some(Object::Alias(target)) => path = target.clone(),
                _ => break,
            }
        }
        let args = match self.ns.objects.get(&path) {
            Some(Object::Method(method)) => method.args,
            Some(Object::Osi) => 1,
            _ => return self.read_path(&path),
        };
        let mut values = Vec::with_capacity(args as usize);
        for _ in 0..args {
            let value = self.arg(c, f)?;
            values.push(value);
        }
        self.call(&path, values)
    }

    /// A DataRefObject: what Name and packages hold.
    fn data(&mut self, c: &mut Cursor, f: &mut Frame) -> Result<Object> {
        self.arg(c, f)
    }

    // Values.

    /// Reads what's at `path`: a field's bits, a value, or a reference to a
    /// device and the like.
    fn read_path(&mut self, path: &str) -> Result<Object> {
        let mut path = path.to_string();
        for _ in 0..8 {
            let object = self.ns.objects.get(&path).cloned().ok_or_else(|| Error::NotFound(path.clone()))?;
            return match object {
                Object::Alias(target) => {
                    path = target;
                    continue;
                }
                Object::Field(field) => self.read_field(&field),
                Object::BufferField { buffer, bit, bits } => {
                    let bytes = buffer.borrow();
                    Ok(bits_to_object(&bytes, bit, bits))
                }
                Object::Integer(_) | Object::String(_) | Object::Buffer(_) | Object::Package(_) | Object::Reference(_) | Object::Uninitialized => {
                    Ok(object)
                }
                Object::Name(target) => Ok(Object::Reference(Ref::Named(target))),
                Object::Method(_) | Object::Osi => self.call(&path, Vec::new()),
                _ => Ok(Object::Reference(Ref::Named(path))),
            };
        }
        Err(Error::TooDeep)
    }

    fn read_ref(&mut self, reference: &Ref) -> Result<Object> {
        match reference {
            Ref::Named(path) => self.read_path(path),
            Ref::Element(items, index) => {
                let item = items.borrow().get(*index).cloned().unwrap_or(Object::Uninitialized);
                match item {
                    Object::Name(path) if self.ns.objects.contains_key(&path) => self.read_path(&path),
                    other => Ok(other),
                }
            }
            Ref::Byte(bytes, index) => Ok(Object::Integer(bytes.borrow().get(*index).copied().unwrap_or(0) as u64)),
        }
    }

    /// A value with any reference followed.
    fn dereferenced(&mut self, value: Object) -> Result<Object> {
        match value {
            Object::Reference(reference) => self.read_ref(&reference),
            Object::Name(path) => self.read_path(&path),
            other => Ok(other),
        }
    }

    #[inline(never)]
    fn integer(&mut self, value: Object, f: &Frame) -> Result<u64> {
        Ok(match self.dereferenced(value)? {
            Object::Integer(v) => v,
            Object::Buffer(bytes) => {
                let bytes = bytes.borrow();
                let width = if f.wide { 8 } else { 4 };
                bytes.iter().take(width).enumerate().fold(0, |v, (i, &b)| v | (b as u64) << (8 * i))
            }
            Object::String(text) => {
                // Implicitly, a string is read as hexadecimal.
                let digits: String = text.trim_start_matches("0x").chars().take_while(|c| c.is_ascii_hexdigit()).take(16).collect();
                f.mask(u64::from_str_radix(&digits, 16).unwrap_or(0))
            }
            // A method that returned nothing gives nothing: zero.
            Object::Uninitialized => 0,
            _ => return Err(Error::Type("not a number")),
        })
    }

    fn buffer(&mut self, value: Object, f: &Frame) -> Result<Vec<u8>> {
        Ok(match self.dereferenced(value)? {
            Object::Integer(v) => v.to_le_bytes()[..if f.wide { 8 } else { 4 }].to_vec(),
            Object::Buffer(bytes) => bytes.borrow().clone(),
            Object::String(text) => {
                let mut bytes = text.into_bytes();
                bytes.push(0);
                bytes
            }
            Object::Uninitialized => Vec::new(),
            _ => return Err(Error::Type("not a buffer")),
        })
    }

    fn string(&mut self, value: Object, f: &Frame) -> Result<String> {
        Ok(match self.dereferenced(value)? {
            Object::String(text) => text,
            Object::Integer(v) => {
                if f.wide { format!("{v:016X}") } else { format!("{v:08X}") }
            }
            Object::Buffer(bytes) => {
                let parts: Vec<String> = bytes.borrow().iter().map(|b| format!("{b:02X}")).collect();
                parts.join(" ")
            }
            Object::Uninitialized => String::new(),
            _ => return Err(Error::Type("not a string")),
        })
    }

    fn concatenate(&mut self, a: Object, b: Object, f: &Frame) -> Result<Object> {
        Ok(match self.dereferenced(a)? {
            Object::String(mut text) => {
                let b = match self.dereferenced(b)? {
                    Object::String(b) => b,
                    other => self.string(other, f)?,
                };
                text.push_str(&b);
                Object::String(text)
            }
            other => {
                let mut bytes = self.buffer(other, f)?;
                let b = self.buffer(b, f)?;
                bytes.extend_from_slice(&b);
                Object::Buffer(shared(bytes))
            }
        })
    }

    #[inline(never)]
    fn compare(&mut self, a: Object, b: Object, f: &Frame) -> Result<core::cmp::Ordering> {
        Ok(match self.dereferenced(a)? {
            Object::String(a) => {
                let b = self.string(b, f)?;
                a.as_bytes().cmp(b.as_bytes())
            }
            Object::Buffer(a) => {
                let b = self.buffer(b, f)?;
                a.borrow().as_slice().cmp(b.as_slice())
            }
            other => {
                let a = self.integer(other, f)?;
                let b = self.integer(b, f)?;
                a.cmp(&b)
            }
        })
    }

    fn arithmetic(&mut self, c: &mut Cursor, f: &mut Frame, operation: fn(u64, u64) -> Option<u64>) -> Result<Object> {
        let a = self.int_arg(c, f)?;
        let b = self.int_arg(c, f)?;
        let target = self.target(c, f)?;
        let result = f.mask(operation(a, b).ok_or(Error::DivideByZero)?);
        self.store(&target, Object::Integer(result), f)?;
        Ok(Object::Integer(result))
    }

    // Targets.

    #[inline(never)]
    fn target(&mut self, c: &mut Cursor, f: &mut Frame) -> Result<Target> {
        let byte = c.peek()?;
        Ok(match byte {
            0x00 => {
                c.at += 1;
                Target::None
            }
            0x60..=0x67 => {
                c.at += 1;
                Target::Local((byte - 0x60) as usize)
            }
            0x68..=0x6E => {
                c.at += 1;
                Target::Arg((byte - 0x68) as usize)
            }
            0x5B if c.peek_at(1) == Some(0x31) => {
                c.at += 2;
                Target::Debug
            }
            0x83 => {
                // DerefOf as a target: whatever the reference points to.
                c.at += 1;
                match self.arg(c, f)? {
                    Object::Reference(reference) => Target::Ref(reference),
                    Object::String(text) => Target::Named(name::normalize(&text)),
                    _ => return Err(Error::Type("DerefOf a target that isn't a reference")),
                }
            }
            byte if name::starts_name(byte) => {
                let name = c.name()?;
                match self.lookup(&f.scope, &name) {
                    Some(path) => Target::Named(path),
                    None => Target::Missing(Self::name_text(&name)),
                }
            }
            _ => match self.arg(c, f)? {
                Object::Reference(reference) => Target::Ref(reference),
                _ => return Err(Error::Type("a target that isn't a name or reference")),
            },
        })
    }

    fn reference(&mut self, target: Target) -> Result<Ref> {
        match target {
            Target::Named(path) => Ok(Ref::Named(path)),
            Target::Ref(reference) => Ok(reference),
            Target::Missing(name) => Err(Error::NotFound(name)),
            _ => Err(Error::Unsupported("a reference to a local or argument")),
        }
    }

    fn read_target(&mut self, target: &Target, f: &mut Frame) -> Result<Object> {
        match target {
            Target::Local(i) => Ok(f.locals[*i].clone()),
            Target::Arg(i) => Ok(f.args[*i].clone()),
            Target::Named(path) => self.read_path(path),
            Target::Ref(reference) => self.read_ref(reference),
            Target::Missing(name) => Err(Error::NotFound(name.clone())),
            Target::None | Target::Debug => Ok(Object::Uninitialized),
        }
    }

    #[inline(never)]
    fn store(&mut self, target: &Target, value: Object, f: &mut Frame) -> Result<()> {
        match target {
            Target::None => Ok(()),
            Target::Local(i) => {
                f.locals[*i] = value.copy();
                Ok(())
            }
            Target::Arg(i) => {
                if let Object::Reference(reference) = &f.args[*i] {
                    let reference = reference.clone();
                    self.store_ref(&reference, value, f)
                } else {
                    f.args[*i] = value.copy();
                    Ok(())
                }
            }
            Target::Debug => {
                let text = match self.dereferenced(value) {
                    Ok(Object::Integer(v)) => format!("{v:#x}"),
                    Ok(Object::String(text)) => text,
                    Ok(other) => self.string(other, f).unwrap_or_default(),
                    Err(_) => String::new(),
                };
                self.hw.debug(&text);
                Ok(())
            }
            Target::Named(path) => self.store_named(path, value, f),
            Target::Ref(reference) => self.store_ref(reference, value, f),
            Target::Missing(name) => Err(Error::NotFound(name.clone())),
        }
    }

    fn store_ref(&mut self, reference: &Ref, value: Object, f: &mut Frame) -> Result<()> {
        match reference {
            Ref::Named(path) => self.store_named(path, value, f),
            Ref::Element(items, index) => {
                let value = self.dereferenced(value)?;
                if let Some(slot) = items.borrow_mut().get_mut(*index) {
                    *slot = value.copy();
                }
                Ok(())
            }
            Ref::Byte(bytes, index) => {
                let value = self.integer(value, f)?;
                if let Some(slot) = bytes.borrow_mut().get_mut(*index) {
                    *slot = value as u8;
                }
                Ok(())
            }
        }
    }

    fn store_named(&mut self, path: &str, value: Object, f: &mut Frame) -> Result<()> {
        let current = self.ns.objects.get(path).cloned().ok_or_else(|| Error::NotFound(path.to_string()))?;
        match current {
            Object::Alias(target) => self.store_named(&target, value, f),
            Object::Field(field) => {
                let bytes = self.field_bytes(value, f)?;
                self.write_field(&field, &bytes)
            }
            Object::BufferField { buffer, bit, bits } => {
                let bytes = self.field_bytes(value, f)?;
                let mut target = buffer.borrow_mut();
                for i in 0..bits {
                    let set = bytes.get((i / 8) as usize).is_some_and(|b| b >> (i % 8) & 1 != 0);
                    let at = bit + i;
                    if let Some(byte) = target.get_mut((at / 8) as usize) {
                        if set { *byte |= 1 << (at % 8) } else { *byte &= !(1 << (at % 8)) }
                    }
                }
                Ok(())
            }
            Object::Integer(_) => {
                let value = self.integer(value, f)?;
                self.define(path.to_string(), Object::Integer(value));
                Ok(())
            }
            Object::String(_) => {
                let value = self.string(value, f)?;
                self.define(path.to_string(), Object::String(value));
                Ok(())
            }
            Object::Buffer(buffer) => {
                let bytes = self.buffer(value, f)?;
                let mut target = buffer.borrow_mut();
                if bytes.len() >= target.len() {
                    *target = bytes;
                } else {
                    target.fill(0);
                    target[..bytes.len()].copy_from_slice(&bytes);
                }
                Ok(())
            }
            Object::Package(_) | Object::Uninitialized | Object::Reference(_) | Object::Name(_) => {
                let value = self.dereferenced(value)?;
                self.define(path.to_string(), value.copy());
                Ok(())
            }
            _ => Err(Error::Type("storing into a device, method or the like")),
        }
    }

    fn field_bytes(&mut self, value: Object, f: &Frame) -> Result<Vec<u8>> {
        Ok(match self.dereferenced(value)? {
            Object::Integer(v) => v.to_le_bytes().to_vec(),
            Object::Buffer(bytes) => bytes.borrow().clone(),
            Object::String(text) => text.into_bytes(),
            other => self.integer(other, f)?.to_le_bytes().to_vec(),
        })
    }

    // Fields.

    fn access_width(field: &Field) -> u64 {
        match field.access {
            1 => 1,
            2 => 2,
            3 => 4,
            4 => 8,
            0 => {
                // Any: the narrowest access the field fits one of.
                let last = field.bit + field.bits.max(1) - 1;
                [1u64, 2, 4].into_iter().find(|w| field.bit / (w * 8) == last / (w * 8)).unwrap_or(1)
            }
            _ => 1,
        }
    }

    fn read_field(&mut self, field: &Field) -> Result<Object> {
        let width = Self::access_width(field);
        let unit_bits = width * 8;
        let mut bytes = vec![0u8; field.bits.div_ceil(8).max(1) as usize];
        if field.bits > 0 {
            let first = field.bit / unit_bits;
            let last = (field.bit + field.bits - 1) / unit_bits;
            for unit in first..=last {
                let value = self.unit(&field.kind, unit * width, width as u8, None)?;
                let unit_start = unit * unit_bits;
                let low = field.bit.max(unit_start);
                let high = (field.bit + field.bits).min(unit_start + unit_bits);
                for b in low..high {
                    if value >> (b - unit_start) & 1 != 0 {
                        let o = b - field.bit;
                        bytes[(o / 8) as usize] |= 1 << (o % 8);
                    }
                }
            }
        }
        Ok(bits_to_object(&bytes, 0, field.bits))
    }

    fn write_field(&mut self, field: &Field, bytes: &[u8]) -> Result<()> {
        let width = Self::access_width(field);
        let unit_bits = width * 8;
        if field.bits == 0 {
            return Ok(());
        }
        let first = field.bit / unit_bits;
        let last = (field.bit + field.bits - 1) / unit_bits;
        for unit in first..=last {
            let unit_start = unit * unit_bits;
            let low = field.bit.max(unit_start);
            let high = (field.bit + field.bits).min(unit_start + unit_bits);
            let whole = low == unit_start && high == unit_start + unit_bits;
            let mut value = if whole {
                0
            } else {
                match field.update {
                    0 => self.unit(&field.kind, unit * width, width as u8, None)?,
                    1 => u64::MAX,
                    _ => 0,
                }
            };
            for b in low..high {
                let o = b - field.bit;
                let set = bytes.get((o / 8) as usize).is_some_and(|x| x >> (o % 8) & 1 != 0);
                let at = b - unit_start;
                if set { value |= 1 << at } else { value &= !(1 << at) }
            }
            if width < 8 {
                value &= (1u64 << unit_bits) - 1;
            }
            self.unit(&field.kind, unit * width, width as u8, Some(value))?;
        }
        Ok(())
    }

    /// Reads or writes one access unit of a field's region.
    fn unit(&mut self, kind: &FieldKind, offset: u64, width: u8, write: Option<u64>) -> Result<u64> {
        let mut scratch = Frame::new(String::from(name::ROOT), true, false);
        match kind {
            FieldKind::Region(region) => self.region(region, offset, width, write),
            FieldKind::Index { index, data } => {
                self.store_named(index, Object::Integer(offset), &mut scratch)?;
                match write {
                    None => {
                        let value = self.read_path(data)?;
                        self.integer(value, &scratch)
                    }
                    Some(value) => {
                        self.store_named(data, Object::Integer(value), &mut scratch)?;
                        Ok(0)
                    }
                }
            }
            FieldKind::Bank { region, bank, value } => {
                self.store_named(bank, Object::Integer(*value), &mut scratch)?;
                self.region(region, offset, width, write)
            }
        }
    }

    fn region(&mut self, path: &str, offset: u64, width: u8, write: Option<u64>) -> Result<u64> {
        let region = match self.ns.objects.get(path) {
            Some(Object::Region(region)) => region.clone(),
            _ => return Err(Error::NotFound(path.to_string())),
        };
        let space = match region.space {
            0 => Space::Memory,
            1 => Space::Io,
            2 => self.pci_address(&region.scope)?,
            3 => Space::EmbeddedControl,
            5 => Space::Cmos,
            other => Space::Other(other),
        };
        let address = region.offset + offset;
        match write {
            None => self.hw.read(space, address, width).ok_or(Error::Hardware(space, address)),
            Some(value) => {
                self.hw.write(space, address, width, value).ok_or(Error::Hardware(space, address))?;
                Ok(0)
            }
        }
    }

    /// The PCI function a region in `scope` is the configuration space of:
    /// the device's `_ADR`, on the bus its host bridge's `_BBN` says.
    fn pci_address(&mut self, scope: &str) -> Result<Space> {
        let adr = format!("{scope}._ADR");
        let adr = match self.ns.objects.contains_key(&adr) {
            true => {
                let value = self.evaluate(&adr, Vec::new())?;
                let frame = Frame::new(String::new(), true, false);
                self.integer(value, &frame)?
            }
            false => 0,
        };
        let mut bus = 0;
        let mut at = Some(scope);
        while let Some(scope) = at {
            let bbn = format!("{scope}._BBN");
            if self.ns.objects.contains_key(&bbn) {
                let value = self.evaluate(&bbn, Vec::new())?;
                let frame = Frame::new(String::new(), true, false);
                bus = self.integer(value, &frame)? as u8;
                break;
            }
            at = name::parent(scope);
        }
        Ok(Space::Pci { bus, device: (adr >> 16) as u8, function: adr as u8 })
    }
}

/// What the arithmetic opcodes do.
fn operation(op: u8) -> fn(u64, u64) -> Option<u64> {
    match op {
        0x72 => |a, b| Some(a.wrapping_add(b)),
        0x74 => |a, b| Some(a.wrapping_sub(b)),
        0x77 => |a, b| Some(a.wrapping_mul(b)),
        0x79 => |a, b| Some(if b >= 64 { 0 } else { a << b }),
        0x7A => |a, b| Some(if b >= 64 { 0 } else { a >> b }),
        0x7B => |a, b| Some(a & b),
        0x7C => |a, b| Some(!(a & b)),
        0x7D => |a, b| Some(a | b),
        0x7E => |a, b| Some(!(a | b)),
        0x7F => |a, b| Some(a ^ b),
        _ => |a, b| a.checked_rem(b),
    }
}

/// `bits` bits from `bit` on: a number if they fit in one, else a buffer.
fn bits_to_object(bytes: &[u8], bit: u64, bits: u64) -> Object {
    let mut out = vec![0u8; bits.div_ceil(8).max(1) as usize];
    for i in 0..bits {
        let at = bit + i;
        if bytes.get((at / 8) as usize).is_some_and(|b| b >> (at % 8) & 1 != 0) {
            out[(i / 8) as usize] |= 1 << (i % 8);
        }
    }
    if bits <= 64 {
        Object::Integer(out.iter().enumerate().fold(0, |v, (i, &b)| v | (b as u64) << (8 * i)))
    } else {
        Object::Buffer(shared(out))
    }
}

fn from_bcd(value: u64) -> u64 {
    let mut result = 0;
    let mut scale = 1;
    let mut value = value;
    while value > 0 {
        result += (value & 0xF) * scale;
        scale *= 10;
        value >>= 4;
    }
    result
}

fn to_bcd(value: u64) -> u64 {
    let mut result = 0;
    let mut shift = 0;
    let mut value = value;
    while value > 0 && shift < 64 {
        result |= (value % 10) << shift;
        value /= 10;
        shift += 4;
    }
    result
}
