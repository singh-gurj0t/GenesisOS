//! A script or module, read: statements and expressions as a tree.
//!
//! Each name used gets a number (`Ident::id`), and each construct that
//! makes a scope (functions, blocks, loops, `catch`, classes) a scope
//! number, so the resolver ([`crate::resolve`]) can say for each name
//! which declaration it means, and the compiler where that lives.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;

use crate::string::JsStr;

pub type Name = JsStr;
pub type ScopeId = u32;

#[derive(Debug, Clone)]
pub struct Ident {
    pub name: Name,
    pub id: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Plus,
    Not,
    BitNot,
    Typeof,
    Void,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Exp,
    Shl,
    Shr,
    UShr,
    BitAnd,
    BitOr,
    BitXor,
    Eq,
    Ne,
    StrictEq,
    StrictNe,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    InstanceOf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogicOp {
    And,
    Or,
    Nullish,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    /// `+=` and the like.
    Op(BinOp),
    /// `&&=`, `||=` and `??=`.
    Logic(LogicOp),
}

#[derive(Debug)]
pub enum Expr {
    Num(f64),
    Str(JsStr),
    /// A BigInt literal's digits (with any 0x/0o/0b prefix).
    BigInt(JsStr),
    Bool(bool),
    Null,
    Template(Box<Template>),
    /// tag`...`: the tag, the template, and the site's number (each site
    /// keeps one strings array).
    Tagged(Box<Expr>, Box<Template>),
    /// A regular expression literal, compiled when the script was read.
    Regex(Rc<crate::regex::Regex>),
    Ident(Ident),
    This,
    /// `super` (only as `super(...)`, `super.name` or `super[key]`).
    Super,
    NewTarget,
    ImportMeta,
    Array(Vec<Item>),
    Object(Vec<Prop>),
    Function(Rc<Function>),
    Class(Rc<Class>),
    Unary(UnOp, Box<Expr>),
    Update { inc: bool, prefix: bool, target: Box<Expr> },
    Binary(BinOp, Box<Expr>, Box<Expr>),
    Logical(LogicOp, Box<Expr>, Box<Expr>),
    Assign(AssignOp, Box<Target>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    /// The callee, the arguments, and whether it's `f?.()`.
    Call(Box<Expr>, Vec<Item>, bool),
    New(Box<Expr>, Vec<Item>),
    /// `object.name`, `object[key]` or `object.#name`, and whether it's
    /// `?.`.
    Member(Box<Expr>, Member, bool),
    /// Where an optional chain (`a?.b.c`) ends: if it short-circuits, the
    /// whole chain is undefined.
    Chain(Box<Expr>),
    Seq(Vec<Expr>),
    Yield(Option<Box<Expr>>, bool),
    Await(Box<Expr>),
    /// `import(specifier)`.
    Import(Box<Expr>),
    /// `#name in object`.
    PrivateIn(JsStr, Box<Expr>),
    /// `(expr)`: kept only while parsing, so `(a) = 1` and `(a, b) => ...`
    /// can be told apart; dropped after.
    Paren(Box<Expr>),
    /// `(a, b = 1, ...rest)` before `=>`: kept only while parsing.
    ArrowParams(Vec<Expr>, Option<Box<Expr>>),
}

#[derive(Debug)]
pub enum Member {
    Name(JsStr),
    Computed(Box<Expr>),
    Private(JsStr),
}

#[derive(Debug)]
pub struct Template {
    /// Each piece of text as read (None: a bad escape, in a tagged
    /// template), and as written.
    pub cooked: Vec<Option<JsStr>>,
    pub raw: Vec<JsStr>,
    pub exprs: Vec<Expr>,
}

/// One of an array literal's or a call's items.
#[derive(Debug)]
pub enum Item {
    Expr(Expr),
    Spread(Expr),
    Hole,
}

/// A property's name in a literal, class or pattern.
#[derive(Debug)]
pub enum PropName {
    /// Written as a name or a string.
    Name(JsStr),
    Num(f64),
    Computed(Box<Expr>),
    Private(JsStr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Method,
    Getter,
    Setter,
}

#[derive(Debug)]
pub enum Prop {
    Value(PropName, Expr),
    /// `{ a }`.
    Shorthand(Ident),
    /// `{ a = 1 }`: only allowed when the literal is really a pattern.
    CoverInit(Ident, Expr),
    Method(PropName, Rc<Function>, MethodKind),
    Spread(Expr),
    /// `__proto__: value`.
    Proto(Expr),
}

/// What's assigned to, or declared: a name, a member, or a pattern.
#[derive(Debug)]
pub enum Target {
    Ident(Ident),
    Member(Expr),
    /// `{a, b: c = 1, ...rest}`.
    Object(Vec<PatProp>, Option<Box<Target>>),
    /// `[a, , b = 2, ...rest]`.
    Array(Vec<Option<PatElem>>, Option<Box<Target>>),
}

#[derive(Debug)]
pub struct PatProp {
    pub key: PropName,
    pub value: Target,
    pub default: Option<Expr>,
}

#[derive(Debug)]
pub struct PatElem {
    pub target: Target,
    pub default: Option<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FuncKind {
    Normal,
    Arrow,
    Method,
    Getter,
    Setter,
    /// A class's constructor (`derived`: one that extends another).
    Constructor { derived: bool },
    /// What sets a class's fields up (made by the parser).
    Fields,
    /// A class's `static { ... }` block.
    StaticBlock,
}

#[derive(Debug)]
pub struct Param {
    pub target: Target,
    pub default: Option<Expr>,
}

#[derive(Debug)]
pub struct Function {
    /// The name it's known by (`f.name`).
    pub name: Option<JsStr>,
    /// A function expression's own name, which its body can see.
    pub self_name: Option<Ident>,
    pub params: Vec<Param>,
    pub rest: Option<Target>,
    pub body: Vec<Stmt>,
    /// An arrow function's body that's just an expression.
    pub expr_body: Option<Box<Expr>>,
    pub kind: FuncKind,
    pub is_async: bool,
    pub is_generator: bool,
    pub strict: bool,
    /// All parameters plain names, without defaults or rest.
    pub simple_params: bool,
    pub scope: ScopeId,
    /// Where its text is in the source (for `toString`).
    pub start: u32,
    pub end: u32,
    pub line: u32,
}

impl Function {
    /// How many parameters come before the first with a default (`f.length`).
    pub fn length(&self) -> usize {
        self.params.iter().take_while(|p| p.default.is_none()).count()
    }
}

#[derive(Debug)]
pub enum ClassMember {
    Method { is_static: bool, key: PropName, func: Rc<Function>, kind: MethodKind },
    Field { is_static: bool, key: PropName, value: Option<Expr> },
    StaticBlock(Vec<Stmt>),
}

#[derive(Debug)]
pub struct Class {
    pub name: Option<Ident>,
    pub extends: Option<Expr>,
    pub constructor: Option<Rc<Function>>,
    pub members: Vec<ClassMember>,
    /// The scope the class's own name and private names live in.
    pub scope: ScopeId,
    /// The functions that set up instance fields, and static fields and
    /// blocks (made by the parser, run by the class).
    pub instance_init: Option<Rc<Function>>,
    pub static_init: Option<Rc<Function>>,
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    Var,
    Let,
    Const,
}

#[derive(Debug)]
pub struct Block {
    pub body: Vec<Stmt>,
    pub scope: ScopeId,
}

#[derive(Debug)]
pub enum ForInit {
    Var(VarKind, Vec<(Target, Option<Expr>)>),
    Expr(Expr),
}

/// The left side of `for (... in/of ...)`.
#[derive(Debug)]
pub enum ForLeft {
    Declare(VarKind, Target),
    Target(Target),
}

#[derive(Debug)]
pub struct Catch {
    pub param: Option<Target>,
    pub body: Block,
    pub scope: ScopeId,
}

#[derive(Debug)]
pub struct Stmt {
    pub kind: StmtKind,
    pub line: u32,
}

#[derive(Debug)]
pub enum StmtKind {
    Expr(Expr),
    Var(VarKind, Vec<(Target, Option<Expr>)>),
    Function(Rc<Function>),
    Class(Rc<Class>),
    Return(Option<Expr>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    Block(Block),
    While(Expr, Box<Stmt>),
    DoWhile(Box<Stmt>, Expr),
    For { init: Option<ForInit>, test: Option<Expr>, update: Option<Expr>, body: Box<Stmt>, scope: ScopeId },
    ForIn { left: ForLeft, right: Expr, body: Box<Stmt>, scope: ScopeId },
    ForOf { left: ForLeft, right: Expr, body: Box<Stmt>, scope: ScopeId, is_await: bool },
    Break(Option<JsStr>),
    Continue(Option<JsStr>),
    Throw(Expr),
    Try(Block, Option<Catch>, Option<Block>),
    /// The value, the scope of the cases, and each case (None for
    /// `default`) with its statements.
    Switch(Expr, ScopeId, Vec<(Option<Expr>, Vec<Stmt>)>),
    Labeled(JsStr, Box<Stmt>),
    With(Expr, Box<Stmt>, ScopeId),
    Debugger,
    Empty,
    Import(ImportDecl),
    Export(ExportDecl),
}

#[derive(Debug)]
pub struct ImportDecl {
    pub specifier: JsStr,
    /// `import x from`.
    pub default: Option<Ident>,
    /// `import * as ns from`.
    pub namespace: Option<Ident>,
    /// `import { a, b as c } from`: (imported name, local binding).
    pub named: Vec<(JsStr, Ident)>,
}

#[derive(Debug)]
pub enum ExportDecl {
    /// `export var/let/const/function/class ...`.
    Decl(Box<Stmt>),
    /// `export default expression` (or a function or class).
    Default(Box<Stmt>, Ident),
    /// `export { a, b as c }` (local, exported), maybe `from` a module
    /// (then the first name is what that module exports).
    Named(Vec<(JsStr, JsStr)>, Option<JsStr>),
    /// `export * from 'm'` / `export * as ns from 'm'`.
    All(JsStr, Option<JsStr>),
}

/// What kind of scope a scope number is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeKind {
    /// A script's top: `var`s and functions are the global object's.
    Script,
    Module,
    Function,
    Block,
    Catch,
    Class,
    /// `with (object)`: names inside may be the object's properties.
    With,
    /// Code run by `eval`.
    Eval,
}

#[derive(Debug)]
pub struct Program {
    pub body: Vec<Stmt>,
    pub scope: ScopeId,
    pub is_module: bool,
    pub strict: bool,
    /// The kind of each scope, by number, and its parent.
    pub scopes: Vec<(ScopeKind, Option<ScopeId>)>,
    /// How many names were numbered.
    pub idents: u32,
    /// Top-level `await` (allowed in modules, and in scripts as consoles
    /// do).
    pub has_await: bool,
}
