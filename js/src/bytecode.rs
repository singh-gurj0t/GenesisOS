//! Compiled code: each function becomes a list of instructions for a
//! register machine ([`crate::vm`]). Each function call has its own
//! registers (variables that no closure needs live there, and
//! intermediate values); instructions name the registers they read and
//! write.
//!
//! Instructions that read or write a named property carry an inline cache
//! ([`Ic`]): the first time, the VM looks the property up and notes the
//! object's shape and where the property was; after that, objects with the
//! same shape are read with one comparison.

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use crate::shape::Shape;
use crate::string::JsStr;
use crate::value::{Obj, PropKey, Value};

pub type Reg = u16;

/// "No register": `this` is undefined, there's no parent class...
pub const NO_REG: Reg = u16::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, Debug)]
pub enum Op {
    // Values.
    Mov { dst: Reg, src: Reg },
    Const { dst: Reg, idx: u32 },
    Int { dst: Reg, value: i32 },
    Undef { dst: Reg },
    Null { dst: Reg },
    Bool { dst: Reg, value: bool },
    This { dst: Reg },
    NewTarget { dst: Reg },
    /// The function being run.
    Callee { dst: Reg },
    /// The function's `arguments` object.
    Arguments { dst: Reg },
    /// The arguments from `from` on, as an array (`...rest`).
    Rest { dst: Reg, from: u16 },

    // Environments (closures' variables).
    PushEnv { size: u16 },
    PopEnv,
    /// A fresh copy of the innermost environment (a loop's next
    /// iteration gets its own `let`s).
    CopyEnv,
    GetEnv { dst: Reg, depth: u16, slot: u16 },
    SetEnv { src: Reg, depth: u16, slot: u16 },

    // Globals: the global object's properties and top-level `let`s.
    GetGlobal { dst: Reg, ic: u32 },
    /// As GetGlobal, but undefined (not an error) if there's none.
    TypeofGlobal { dst: Reg, ic: u32 },
    SetGlobal { src: Reg, ic: u32 },
    /// A script's top-level `let`/`const`/class (`kind` 0 let, 1 const).
    DeclareLex { src: Reg, ic: u32, kind: u8 },
    /// A script's `var`s and functions, before it runs: names in
    /// constant `idx` (an array), made undefined unless they exist.
    DeclareVars { idx: u32 },
    /// A top-level `let`/`const` (of any script) by its slot among them
    /// (fixed: they're never removed).
    GetLex { dst: Reg, slot: u32 },
    SetLex { src: Reg, slot: u32 },

    // Properties.
    GetProp { dst: Reg, obj: Reg, ic: u32 },
    SetProp { obj: Reg, src: Reg, ic: u32 },
    GetElem { dst: Reg, obj: Reg, key: Reg },
    SetElem { obj: Reg, key: Reg, src: Reg },
    DeleteProp { dst: Reg, obj: Reg, ic: u32 },
    DeleteElem { dst: Reg, obj: Reg, key: Reg },
    In { dst: Reg, key: Reg, obj: Reg },
    /// An object literal's `name: value` (made, not set: no setters).
    InitProp { obj: Reg, src: Reg, ic: u32 },
    /// `[key]: value` in a literal or class, with these attributes.
    DefineProp { obj: Reg, key: Reg, src: Reg, flags: u8 },
    /// A getter (`setter` false) or setter.
    DefineAccessor { obj: Reg, key: Reg, func: Reg, setter: bool, enumerable: bool },
    /// `{...src}`: copies own enumerable properties.
    CopyProps { dst: Reg, src: Reg },
    /// `{a, b, ...rest} = src`: a copy without the `count` keys in
    /// registers from `keys`.
    ObjectRest { dst: Reg, src: Reg, keys: Reg, count: u16 },
    /// `__proto__: value` in a literal.
    SetProto { obj: Reg, proto: Reg },
    /// `super[key]`, `super[key] = src`.
    GetSuper { dst: Reg, key: Reg },
    SetSuper { key: Reg, src: Reg },
    /// `obj.#name` (the private name, a symbol, is in `name`).
    GetPrivate { dst: Reg, obj: Reg, name: Reg },
    SetPrivate { obj: Reg, name: Reg, src: Reg },
    DefinePrivate { obj: Reg, name: Reg, src: Reg },
    /// `#name in obj`.
    HasPrivate { dst: Reg, obj: Reg, name: Reg },
    /// A fresh private name (described by constant `idx`).
    NewPrivate { dst: Reg, idx: u32 },
    /// A private method or accessor, defined on `obj` (non-writable).
    DefinePrivateMethod { obj: Reg, name: Reg, func: Reg, kind: u8 },

    // Operators.
    Add { dst: Reg, a: Reg, b: Reg },
    Sub { dst: Reg, a: Reg, b: Reg },
    Mul { dst: Reg, a: Reg, b: Reg },
    Div { dst: Reg, a: Reg, b: Reg },
    Mod { dst: Reg, a: Reg, b: Reg },
    Exp { dst: Reg, a: Reg, b: Reg },
    Shl { dst: Reg, a: Reg, b: Reg },
    Shr { dst: Reg, a: Reg, b: Reg },
    UShr { dst: Reg, a: Reg, b: Reg },
    BitAnd { dst: Reg, a: Reg, b: Reg },
    BitOr { dst: Reg, a: Reg, b: Reg },
    BitXor { dst: Reg, a: Reg, b: Reg },
    Eq { dst: Reg, a: Reg, b: Reg },
    Ne { dst: Reg, a: Reg, b: Reg },
    StrictEq { dst: Reg, a: Reg, b: Reg },
    StrictNe { dst: Reg, a: Reg, b: Reg },
    Compare { dst: Reg, a: Reg, b: Reg, cmp: Cmp },
    InstanceOf { dst: Reg, a: Reg, b: Reg },
    /// `a + n` for a small whole number.
    AddInt { dst: Reg, a: Reg, value: i16 },
    Neg { dst: Reg, src: Reg },
    Plus { dst: Reg, src: Reg },
    Not { dst: Reg, src: Reg },
    BitNot { dst: Reg, src: Reg },
    Typeof { dst: Reg, src: Reg },
    /// `++`/`--`: ToNumeric, then one more or less.
    Inc { dst: Reg, src: Reg },
    Dec { dst: Reg, src: Reg },
    ToNumeric { dst: Reg, src: Reg },
    ToPropertyKey { dst: Reg, src: Reg },
    /// Joins `count` registers from `start` as strings (templates).
    Concat { dst: Reg, start: Reg, count: u16 },

    // Jumps.
    Jump { to: u32 },
    JumpIf { cond: Reg, to: u32 },
    JumpIfNot { cond: Reg, to: u32 },
    JumpIfNullish { src: Reg, to: u32 },
    JumpIfNotNullish { src: Reg, to: u32 },
    JumpIfUndefined { src: Reg, to: u32 },
    JumpIfNotUndefined { src: Reg, to: u32 },
    /// Jumps unless `a cmp b` (loops' conditions, fused).
    JumpIfNotCompare { a: Reg, b: Reg, cmp: Cmp, to: u32 },
    /// Jumps unless `a cmp value` for a small whole number.
    JumpIfNotCompareInt { a: Reg, value: i32, cmp: Cmp, to: u32 },
    /// Jumps if `a cmp b` (the test at the bottom of a loop).
    JumpIfCompare { a: Reg, b: Reg, cmp: Cmp, to: u32 },
    /// Jumps if `a cmp value` for a small whole number.
    JumpIfCompareInt { a: Reg, value: i32, cmp: Cmp, to: u32 },
    /// Jumps if register `src` holds the number `value` (finally's ways
    /// out).
    JumpIfInt { src: Reg, value: i32, to: u32 },

    // Calls.
    Call { dst: Reg, func: Reg, this: Reg, args: Reg, argc: u16 },
    /// With the arguments in an array.
    CallSpread { dst: Reg, func: Reg, this: Reg, args: Reg },
    New { dst: Reg, func: Reg, args: Reg, argc: u16 },
    NewSpread { dst: Reg, func: Reg, args: Reg },
    SuperCall { dst: Reg, args: Reg, argc: u16 },
    SuperCallSpread { dst: Reg, args: Reg },
    Return { src: Reg },
    Throw { src: Reg },
    /// Throws a new error: kind (0 TypeError, 1 ReferenceError, 2
    /// SyntaxError, 3 RangeError), message in constant `msg`.
    ThrowError { kind: u8, msg: u32 },

    // Objects and functions.
    NewObject { dst: Reg },
    /// An array of `count` registers from `start`.
    NewArray { dst: Reg, start: Reg, count: u16 },
    ArrayPush { arr: Reg, src: Reg },
    ArraySpread { arr: Reg, src: Reg },
    ArrayHole { arr: Reg },
    Closure { dst: Reg, func: u32 },
    /// A class: its constructor (function `func`) in `dst`, its prototype
    /// in `proto`, extending `parent` (NO_REG: nothing; `extends null`
    /// is an undefined... no: null in parent).
    Class { dst: Reg, proto: Reg, func: u32, parent: Reg },
    /// The object `func`'s `super` refers to.
    SetHome { func: Reg, home: Reg },
    /// The function that sets up a class's instance fields.
    SetFields { class: Reg, func: Reg },
    /// Names a function made for a computed key (prefix 0 none, 1
    /// "get ", 2 "set ").
    SetFunctionName { func: Reg, name: Reg, prefix: u8 },
    Regex { dst: Reg, idx: u32 },
    /// A tagged template's strings array (made once per site).
    Template { dst: Reg, idx: u32 },

    // Iteration.
    /// An iterator for `src`, in `dst` and `dst + 1` (`async`: for
    /// `for await`).
    GetIter { dst: Reg, src: Reg, is_async: bool },
    /// The next value into `dst`, or jumps to `done`.
    IterNext { dst: Reg, iter: Reg, done: u32 },
    /// Tells the iterator it won't be read any more (`return()`).
    IterClose { iter: Reg },
    /// Calls the iterator's `next()` (for `for await`, which awaits the
    /// result before IterResult reads it).
    IterCall { dst: Reg, iter: Reg },
    /// An iterator result's value into `dst`, or jumps to `done`.
    IterResult { dst: Reg, src: Reg, done: u32 },
    /// `for (key in obj)`: the keys, in `dst`.
    ForIn { dst: Reg, obj: Reg },
    ForInNext { dst: Reg, iter: Reg, done: u32 },

    // Generators and async functions.
    /// Gives `src` to whoever's iterating; what they send back lands in
    /// `dst`.
    Yield { dst: Reg, src: Reg },
    /// `yield*`: one step of passing the iterator in `iter` (and
    /// `iter + 1`) through; `dst` gets its result when it's done, else
    /// the generator yields and comes back to this instruction.
    YieldStar { dst: Reg, iter: Reg, sent: Reg },
    Await { dst: Reg, src: Reg },
    /// A generator has set up its parameters: it stops here until first
    /// asked for a value.
    GeneratorStart,

    // Exceptions.
    /// What's thrown until the matching TryEnd jumps to `handler`, with
    /// the thrown value in `exc` (`finally`: catches generators' early
    /// returns too).
    TryStart { handler: u32, exc: Reg, finally: bool },
    TryEnd,

    // `with`.
    /// Jumps to `to` if `obj` has the property named by cache `ic` (and
    /// `Symbol.unscopables` doesn't hide it).
    JumpIfHas { obj: Reg, ic: u32, to: u32 },

    // Modules.
    ImportMeta { dst: Reg },
    DynamicImport { dst: Reg, src: Reg },
    /// An imported binding's value (`idx`: which import).
    GetImport { dst: Reg, idx: u32 },
    /// An imported namespace object.
    GetNamespace { dst: Reg, idx: u32 },

    /// The global object.
    GlobalObject { dst: Reg },
    Debugger,
    Nop,
}

/// What a property cache remembered.
#[derive(Clone, Copy, Default)]
pub struct Cache {
    /// The shape objects had (0: nothing cached yet).
    pub shape: u64,
    pub slot: u32,
    pub kind: u8,
    /// For hits along the prototypes: which object had it, valid while
    /// no prototype has changed (`epoch`).
    pub holder: usize,
    pub epoch: u32,
    /// For the globals cache: the top-level lets' shape when cached.
    pub lex_shape: u64,
}

pub const CACHE_EMPTY: u8 = 0;
pub const CACHE_OWN: u8 = 1;
pub const CACHE_PROTO: u8 = 2;
pub const CACHE_OWN_GETTER: u8 = 3;
pub const CACHE_PROTO_GETTER: u8 = 4;
/// A store that adds the property: shape `shape` becomes `next`.
pub const CACHE_ADD: u8 = 5;
/// A store into an own setter, or along the prototypes.
pub const CACHE_PROTO_SETTER: u8 = 6;
/// For globals: found among the top-level lets.
pub const CACHE_LEX: u8 = 7;

/// One instruction's property cache: the key it's for, and what it saw.
pub struct Ic {
    pub key: PropKey,
    pub cache: Cell<Cache>,
    /// For adding stores: the shape after adding.
    pub next: RefCell<Option<Rc<Shape>>>,
    /// For hits along the prototypes: the object that had it.
    pub holder: RefCell<Option<Obj>>,
    /// The key is "length" (arrays and strings have it without shapes).
    pub is_length: bool,
}

impl Ic {
    pub fn new(key: PropKey) -> Ic {
        let is_length = matches!(&key, PropKey::Str(s) if s.as_str() == "length");
        Ic { key, cache: Cell::new(Cache::default()), next: RefCell::new(None), holder: RefCell::new(None), is_length }
    }
}

pub const STRICT: u32 = 1;
pub const ARROW: u32 = 2;
pub const ASYNC: u32 = 4;
pub const GENERATOR: u32 = 8;
pub const METHOD: u32 = 16;
pub const CONSTRUCTOR: u32 = 32;
pub const DERIVED: u32 = 64;
/// Keeps all its arguments (for `arguments` or `...rest`).
pub const KEEPS_ARGS: u32 = 128;
/// A class constructor (only `new` may call it).
pub const CLASS_CONSTRUCTOR: u32 = 256;
/// Built in (written in JavaScript, but shown as native code).
pub const BUILTIN: u32 = 512;
/// A script's or module's top level.
pub const TOP_LEVEL: u32 = 1024;
/// A getter or setter (can't be `new`ed).
pub const ACCESSOR: u32 = 2048;
/// Uses `super` (itself or in an arrow function inside): needs its home
/// object.
pub const USES_SUPER: u32 = 4096;

/// A script's source, kept for `Function.prototype.toString`.
pub struct Source {
    pub text: Rc<str>,
    pub name: JsStr,
}

pub struct FunctionCode {
    pub name: JsStr,
    pub ops: Vec<Op>,
    pub consts: Vec<Value>,
    pub ics: Vec<Ic>,
    pub funcs: Vec<Rc<FunctionCode>>,
    /// Regular expressions' patterns and flags (compiled once, here).
    pub regexes: Vec<Rc<crate::regex::Regex>>,
    /// Tagged templates' strings arrays, made on first use.
    pub templates: Vec<(Vec<Option<JsStr>>, Vec<JsStr>, RefCell<Option<Obj>>)>,
    /// Imports' bindings (modules), linked before the module runs.
    pub imports: RefCell<Vec<crate::module::ImportCell>>,
    pub nregs: u16,
    /// How many registers the parameters take (the first ones).
    pub nparams: u16,
    /// `f.length`.
    pub length: u16,
    pub flags: u32,
    /// (instruction, line) where lines change.
    pub lines: Vec<(u32, u32)>,
    pub source: Option<Rc<Source>>,
    pub start: u32,
    pub end: u32,
    /// The module this code belongs to, if any.
    pub module: RefCell<Option<alloc::rc::Weak<crate::module::Module>>>,
}

impl FunctionCode {
    pub fn is(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    /// The line an instruction came from.
    pub fn line_at(&self, pc: usize) -> u32 {
        let mut line = 0;
        for &(at, l) in &self.lines {
            if at as usize > pc {
                break;
            }
            line = l;
        }
        line
    }

    /// The function's text, if kept.
    pub fn text(&self) -> Option<&str> {
        let source = self.source.as_ref()?;
        source.text.get(self.start as usize..self.end as usize)
    }
}

impl FunctionCode {
    /// The instructions, one a line, and those of the functions inside
    /// (for looking at what the compiler made).
    pub fn dump(&self) -> alloc::string::String {
        use core::fmt::Write;
        let mut out = alloc::string::String::new();
        let _ = writeln!(out, "function {} ({} registers, {} params)", self.name, self.nregs, self.nparams);
        for (i, op) in self.ops.iter().enumerate() {
            let _ = writeln!(out, "  {i:4}  {op:?}");
        }
        for f in &self.funcs {
            out.push_str(&f.dump());
        }
        out
    }
}
