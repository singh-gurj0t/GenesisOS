//! A script, read: statements and expressions as a tree.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;

pub type Name = Rc<str>;

#[derive(Debug)]
pub enum Expr {
    Number(f64),
    Str(Name),
    /// Text pieces, and the expressions between them.
    Template(Vec<Name>, Vec<Expr>),
    Bool(bool),
    Null,
    /// A regular expression literal, compiled when the script was read.
    Regex(Rc<crate::regex::Regex>),
    Ident(Name),
    This,
    /// `super` (only as `super(...)` or `super.name`).
    Super,
    Array(Vec<Item>),
    Object(Vec<Prop>),
    Function(Rc<Function>),
    Class(Rc<Class>),
    Unary(&'static str, Box<Expr>),
    Update { op: &'static str, prefix: bool, target: Box<Expr> },
    Binary(&'static str, Box<Expr>, Box<Expr>),
    /// `&&`, `||` and `??`.
    Logical(&'static str, Box<Expr>, Box<Expr>),
    /// `=`, `+=` and the like; `target` is a name, member or pattern.
    Assign(&'static str, Box<Pattern>, Box<Expr>),
    Conditional(Box<Expr>, Box<Expr>, Box<Expr>),
    /// The callee, the arguments, and whether it's `f?.()`.
    Call(Box<Expr>, Vec<Item>, bool),
    New(Box<Expr>, Vec<Item>),
    /// `await value`.
    Await(Box<Expr>),
    /// `object.name` or `object[key]`, and whether it's `?.`.
    Member(Box<Expr>, Box<Key>, bool),
    Sequence(Vec<Expr>),
}

/// A property name: written out, or worked out (`[key]`).
#[derive(Debug)]
pub enum Key {
    Static(Name),
    Computed(Expr),
}

/// One of an array literal's or a call's items.
#[derive(Debug)]
pub enum Item {
    Expr(Expr),
    Spread(Expr),
    Hole,
}

#[derive(Debug)]
pub enum Prop {
    Value(Key, Expr),
    Getter(Key, Rc<Function>),
    Setter(Key, Rc<Function>),
    Spread(Expr),
}

/// What's assigned to: a name, a member, or a destructuring pattern.
#[derive(Debug)]
pub enum Pattern {
    Name(Name),
    Member(Expr),
    /// `{a, b: c = 1, ...rest}`.
    Object(Vec<(Key, Pattern, Option<Expr>)>, Option<Box<Pattern>>),
    /// `[a, , b = 2, ...rest]`.
    Array(Vec<Option<(Pattern, Option<Expr>)>>, Option<Box<Pattern>>),
}

#[derive(Debug)]
pub struct Function {
    pub name: Option<Name>,
    /// Each parameter, with its default.
    pub params: Vec<(Pattern, Option<Expr>)>,
    pub rest: Option<Pattern>,
    pub body: Vec<Stmt>,
    pub arrow: bool,
    /// An `async` function: it gives back a promise, and may `await`.
    pub is_async: bool,
    /// The names `var` declares in its body (found once, when read).
    pub vars: Vec<Name>,
}

#[derive(Debug)]
pub struct Class {
    pub name: Option<Name>,
    pub extends: Option<Expr>,
    pub constructor: Option<Rc<Function>>,
    /// Methods, getters and setters: (static?, key, kind, function).
    pub members: Vec<(bool, Key, MethodKind, Rc<Function>)>,
    /// Fields: (static?, key, initial value).
    pub fields: Vec<(bool, Key, Option<Expr>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MethodKind {
    Method,
    Getter,
    Setter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarKind {
    Var,
    Let,
    Const,
}

#[derive(Debug)]
pub enum Stmt {
    Expr(Expr),
    Var(VarKind, Vec<(Pattern, Option<Expr>)>),
    Function(Rc<Function>),
    Class(Rc<Class>),
    Return(Option<Expr>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    Block(Vec<Stmt>),
    While(Expr, Box<Stmt>),
    DoWhile(Box<Stmt>, Expr),
    For(Option<Box<Stmt>>, Option<Expr>, Option<Expr>, Box<Stmt>),
    /// `for (x in object)` (`of` false) or `for (x of things)`.
    ForIn { declare: Option<VarKind>, target: Pattern, object: Expr, body: Box<Stmt>, of: bool },
    Break(Option<Name>),
    Continue(Option<Name>),
    Throw(Expr),
    Try(Vec<Stmt>, Option<(Option<Pattern>, Vec<Stmt>)>, Option<Vec<Stmt>>),
    /// The value, and each case (`None` for `default`) with its statements.
    Switch(Expr, Vec<(Option<Expr>, Vec<Stmt>)>),
    Labeled(Name, Box<Stmt>),
    Empty,
}
