//! Working out what each name means: which declaration (`var`, `let`,
//! parameter, function...) a use refers to, or that it's a global; and
//! which variables functions made inside can see, so must live in an
//! environment (the rest live in the VM's registers, which is quicker).

use alloc::vec;
use alloc::vec::Vec;

use crate::ast::*;
use crate::parser::bound_names;
use crate::string::JsStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclKind {
    Var,
    Let,
    Const,
    Function,
    /// A class's own name, inside the class.
    ClassName,
    Param,
    Catch,
    /// A function's `arguments`.
    Arguments,
    /// A function expression's own name, inside it (can't be changed).
    SelfName,
    Import,
    /// What `with` looks names up in.
    With,
}

#[derive(Debug)]
pub struct Decl {
    pub name: JsStr,
    pub kind: DeclKind,
    pub scope: ScopeId,
    /// The function (scope) it belongs to.
    pub func: ScopeId,
    /// A function made inside uses it, so it lives in an environment.
    pub captured: bool,
}

impl Decl {
    pub fn is_const(&self) -> bool {
        matches!(self.kind, DeclKind::Const | DeclKind::ClassName | DeclKind::Import)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ref {
    None,
    Decl(u32),
    /// A global (the global object's property, or a top-level `let`).
    Global,
    /// Inside `with`: look in these objects first (see `dynamic`).
    Dynamic(u32),
}

#[derive(Debug)]
pub struct ScopeInfo {
    pub kind: ScopeKind,
    pub parent: Option<ScopeId>,
    pub func: ScopeId,
    pub decls: Vec<u32>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct FuncInfo {
    pub uses_arguments: bool,
    pub uses_this: bool,
    /// Has a direct `eval(...)`.
    pub has_eval: bool,
}

pub struct Resolution {
    pub refs: Vec<Ref>,
    pub decls: Vec<Decl>,
    pub scopes: Vec<ScopeInfo>,
    pub funcs: Vec<FuncInfo>,
    /// For `Ref::Dynamic`: the `with` declarations to look in (innermost
    /// first), and where the name is otherwise.
    pub dynamic: Vec<(Vec<u32>, Ref)>,
    /// Sloppy code's functions declared in blocks are also the enclosing
    /// function's variables: (the declaration's name id, that variable).
    pub annex_b: Vec<(u32, u32)>,
}

impl Resolution {
    pub fn decl_of(&self, id: &Ident) -> Option<&Decl> {
        match self.refs[id.id as usize] {
            Ref::Decl(d) => Some(&self.decls[d as usize]),
            _ => None,
        }
    }

    /// Whether a scope has variables that must live in an environment.
    pub fn needs_env(&self, scope: ScopeId) -> bool {
        self.scopes[scope as usize].decls.iter().any(|&d| self.decls[d as usize].captured)
    }
}

pub fn resolve(program: &Program) -> Resolution {
    let mut r = Resolver {
        out: Resolution {
            refs: vec![Ref::None; program.idents as usize],
            decls: Vec::new(),
            scopes: program.scopes.iter().map(|&(kind, _)| ScopeInfo { kind, parent: None, func: 0, decls: Vec::new() }).collect(),
            funcs: vec![FuncInfo::default(); program.scopes.len()],
            dynamic: Vec::new(),
            annex_b: Vec::new(),
        },
        stack: Vec::new(),
        strict: program.strict,
        arrow: vec![false; program.scopes.len()],
        declared: vec![false; program.scopes.len()],
    };
    r.program(program);
    r.out
}

struct Resolver {
    out: Resolution,
    /// The scopes around the code being looked at, innermost last.
    stack: Vec<ScopeId>,
    strict: bool,
    /// Which scopes are arrow functions'.
    arrow: Vec<bool>,
    /// Which scopes are function declarations' (their name is a variable
    /// outside them).
    declared: Vec<bool>,
}

impl Resolver {
    fn current(&self) -> ScopeId {
        *self.stack.last().unwrap()
    }

    fn func_of(&self, scope: ScopeId) -> ScopeId {
        self.out.scopes[scope as usize].func
    }

    fn enter(&mut self, scope: ScopeId) {
        let parent = self.stack.last().copied();
        let parent_func = parent.map(|p| self.out.scopes[p as usize].func);
        let info = &mut self.out.scopes[scope as usize];
        info.parent = parent;
        let is_func = matches!(info.kind, ScopeKind::Function | ScopeKind::Script | ScopeKind::Module | ScopeKind::Eval);
        info.func = if is_func { scope } else { parent_func.unwrap_or(scope) };
        self.stack.push(scope);
    }

    fn leave(&mut self) {
        self.stack.pop();
    }

    /// Declares `name` in `scope` (once: a second `var x` is the same x).
    fn declare(&mut self, scope: ScopeId, id: &Ident, kind: DeclKind) -> u32 {
        let existing = self.out.scopes[scope as usize].decls.iter().copied().find(|&d| self.out.decls[d as usize].name == id.name);
        let d = match existing {
            Some(d) => {
                let decl = &mut self.out.decls[d as usize];
                // A function declaration replaces a var or parameter of
                // the same name (both are the one variable).
                if kind == DeclKind::Function && matches!(decl.kind, DeclKind::Var | DeclKind::SelfName) {
                    decl.kind = DeclKind::Function;
                }
                if decl.kind == DeclKind::SelfName && kind != DeclKind::SelfName {
                    decl.kind = kind;
                }
                d
            }
            None => {
                let d = self.out.decls.len() as u32;
                let func = self.out.scopes[scope as usize].func;
                self.out.decls.push(Decl { name: id.name.clone(), kind, scope, func, captured: false });
                self.out.scopes[scope as usize].decls.push(d);
                d
            }
        };
        self.out.refs[id.id as usize] = Ref::Decl(d);
        d
    }

    /// Declares a name made up by the engine (`arguments`, `with`'s
    /// object).
    fn declare_hidden(&mut self, scope: ScopeId, name: &str, kind: DeclKind) -> u32 {
        let name = JsStr::new(name);
        if let Some(d) = self.out.scopes[scope as usize].decls.iter().copied().find(|&d| self.out.decls[d as usize].name == name) {
            return d;
        }
        let d = self.out.decls.len() as u32;
        let func = self.out.scopes[scope as usize].func;
        self.out.decls.push(Decl { name, kind, scope, func, captured: false });
        self.out.scopes[scope as usize].decls.push(d);
        d
    }

    fn is_top_level(&self, scope: ScopeId) -> bool {
        matches!(self.out.scopes[scope as usize].kind, ScopeKind::Script | ScopeKind::Eval)
    }

    /// Finds what `id` (a use) refers to.
    fn reference(&mut self, id: &Ident) {
        let here = self.current();
        let here_func = self.func_of(here);
        let mut withs: Vec<u32> = Vec::new();
        let mut found = Ref::Global;
        for i in (0..self.stack.len()).rev() {
            let scope = self.stack[i];
            let kind = self.out.scopes[scope as usize].kind;
            if kind == ScopeKind::With {
                let d = self.declare_hidden(scope, "%with", DeclKind::With);
                if self.out.decls[d as usize].func != here_func {
                    self.out.decls[d as usize].captured = true;
                }
                withs.push(d);
                continue;
            }
            if self.is_top_level(scope) {
                // A script's own names are globals.
                break;
            }
            if let Some(d) = self.out.scopes[scope as usize].decls.iter().copied().find(|&d| self.out.decls[d as usize].name == id.name && self.out.decls[d as usize].kind != DeclKind::With) {
                found = Ref::Decl(d);
                break;
            }
            // `arguments`, in the nearest function that isn't an arrow.
            if kind == ScopeKind::Function && id.name.as_str() == "arguments" && self.function_has_arguments(scope) {
                let d = self.declare_hidden(scope, "arguments", DeclKind::Arguments);
                self.out.funcs[scope as usize].uses_arguments = true;
                found = Ref::Decl(d);
                break;
            }
        }
        if let Ref::Decl(d) = found
            && self.out.decls[d as usize].func != here_func
        {
            self.out.decls[d as usize].captured = true;
        }
        self.out.refs[id.id as usize] = if withs.is_empty() {
            found
        } else {
            self.out.dynamic.push((withs, found));
            Ref::Dynamic((self.out.dynamic.len() - 1) as u32)
        };
    }

    fn function_has_arguments(&self, scope: ScopeId) -> bool {
        self.out.scopes[scope as usize].kind == ScopeKind::Function && !self.arrow[scope as usize]
    }

    // Declarations, found before the code that uses them.

    /// `var`s in `body` (not in functions inside), and, in sloppy code,
    /// functions declared in blocks.
    fn collect_vars<'a>(&self, body: &'a [Stmt], top: bool, out: &mut Vec<(&'a Ident, bool)>) {
        for stmt in body {
            self.collect_vars_stmt(stmt, top, out);
        }
    }

    fn collect_vars_stmt<'a>(&self, stmt: &'a Stmt, top: bool, out: &mut Vec<(&'a Ident, bool)>) {
        match &stmt.kind {
            StmtKind::Var(VarKind::Var, list) => {
                for (target, _) in list {
                    let mut names = Vec::new();
                    bound_names(target, &mut names);
                    out.extend(names.into_iter().map(|n| (n, false)));
                }
            }
            StmtKind::Function(f) if !top && !self.strict && !f.is_async && !f.is_generator => {
                if let Some(name) = &f.self_name {
                    out.push((name, true));
                }
            }
            StmtKind::If(_, a, b) => {
                self.collect_vars_stmt(a, false, out);
                if let Some(b) = b {
                    self.collect_vars_stmt(b, false, out);
                }
            }
            StmtKind::Block(b) => self.collect_vars(&b.body, false, out),
            StmtKind::While(_, body) | StmtKind::DoWhile(body, _) | StmtKind::Labeled(_, body) | StmtKind::With(_, body, _) => self.collect_vars_stmt(body, false, out),
            StmtKind::For { init, body, .. } => {
                if let Some(ForInit::Var(VarKind::Var, list)) = init {
                    for (target, _) in list {
                        let mut names = Vec::new();
                        bound_names(target, &mut names);
                        out.extend(names.into_iter().map(|n| (n, false)));
                    }
                }
                self.collect_vars_stmt(body, false, out);
            }
            StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
                if let ForLeft::Declare(VarKind::Var, target) = left {
                    let mut names = Vec::new();
                    bound_names(target, &mut names);
                    out.extend(names.into_iter().map(|n| (n, false)));
                }
                self.collect_vars_stmt(body, false, out);
            }
            StmtKind::Try(block, catch, finally) => {
                self.collect_vars(&block.body, false, out);
                if let Some(c) = catch {
                    self.collect_vars(&c.body.body, false, out);
                }
                if let Some(f) = finally {
                    self.collect_vars(&f.body, false, out);
                }
            }
            StmtKind::Switch(_, _, cases) => {
                for (_, body) in cases {
                    self.collect_vars(body, false, out);
                }
            }
            StmtKind::Export(ExportDecl::Decl(inner)) => self.collect_vars_stmt(inner, top, out),
            _ => {}
        }
    }

    /// Declares the `let`s, `const`s, classes and functions directly in a
    /// body, in `scope`.
    fn declare_lexical(&mut self, body: &[Stmt], scope: ScopeId) {
        for stmt in body {
            self.declare_lexical_stmt(stmt, scope);
        }
    }

    fn declare_lexical_stmt(&mut self, stmt: &Stmt, scope: ScopeId) {
        match &stmt.kind {
            StmtKind::Var(kind @ (VarKind::Let | VarKind::Const), list) => {
                let kind = if *kind == VarKind::Let { DeclKind::Let } else { DeclKind::Const };
                for (target, _) in list {
                    let mut names = Vec::new();
                    bound_names(target, &mut names);
                    for n in names {
                        self.declare(scope, n, kind);
                    }
                }
            }
            StmtKind::Class(c) => {
                if let Some(name) = &c.name {
                    self.declare(scope, name, DeclKind::Let);
                }
            }
            StmtKind::Function(f) => {
                if let Some(name) = &f.self_name {
                    let kind = self.out.scopes[scope as usize].kind;
                    let is_func_level = matches!(kind, ScopeKind::Function | ScopeKind::Script | ScopeKind::Module | ScopeKind::Eval);
                    self.declare(scope, name, if is_func_level { DeclKind::Function } else { DeclKind::Let });
                }
            }
            StmtKind::Export(ExportDecl::Decl(inner)) => self.declare_lexical_stmt(inner, scope),
            StmtKind::Export(ExportDecl::Default(inner, local)) => {
                match &inner.kind {
                    StmtKind::Function(f) => {
                        if let Some(name) = &f.self_name {
                            self.declare(scope, name, DeclKind::Function);
                        }
                    }
                    StmtKind::Class(c) => {
                        if let Some(name) = &c.name {
                            self.declare(scope, name, DeclKind::Let);
                        }
                    }
                    _ => {}
                }
                self.declare(scope, local, DeclKind::Let);
            }
            StmtKind::Import(decl) => {
                for id in decl.default.iter().chain(decl.namespace.iter()).chain(decl.named.iter().map(|(_, l)| l)) {
                    self.declare(scope, id, DeclKind::Import);
                }
            }
            _ => {}
        }
    }

    // The tree.

    fn program(&mut self, program: &Program) {
        self.enter(program.scope);
        let scope = program.scope;
        if program.is_module {
            let mut vars = Vec::new();
            self.collect_vars(&program.body, true, &mut vars);
            for (id, _) in vars {
                self.declare(scope, id, DeclKind::Var);
            }
            self.declare_lexical(&program.body, scope);
        } else {
            // A script's declarations are globals: nothing to declare,
            // but the names inside must still be numbered as globals.
            let mut vars = Vec::new();
            self.collect_vars(&program.body, true, &mut vars);
            for (id, _) in vars {
                self.out.refs[id.id as usize] = Ref::Global;
            }
            self.mark_globals(&program.body);
        }
        self.statements(&program.body);
        if program.is_module {
            // Other modules read a module's variables: they all live in
            // its environment.
            for &d in &self.out.scopes[scope as usize].decls {
                self.out.decls[d as usize].captured = true;
            }
        }
        self.leave();
    }

    /// A script's top-level `let`/`const`/class/function names: globals.
    fn mark_globals(&mut self, body: &[Stmt]) {
        for stmt in body {
            match &stmt.kind {
                StmtKind::Var(_, list) => {
                    for (target, _) in list {
                        let mut names = Vec::new();
                        bound_names(target, &mut names);
                        for n in names {
                            self.out.refs[n.id as usize] = Ref::Global;
                        }
                    }
                }
                StmtKind::Class(c) => {
                    if let Some(n) = &c.name {
                        self.out.refs[n.id as usize] = Ref::Global;
                    }
                }
                StmtKind::Function(f) => {
                    if let Some(n) = &f.self_name {
                        self.out.refs[n.id as usize] = Ref::Global;
                    }
                }
                _ => {}
            }
        }
    }

    fn statements(&mut self, body: &[Stmt]) {
        for stmt in body {
            self.statement(stmt);
        }
    }

    fn block_scope(&mut self, body: &[Stmt], scope: ScopeId) {
        self.enter(scope);
        self.declare_lexical(body, scope);
        self.annex_b(body, scope);
        self.statements(body);
        self.leave();
    }

    /// Links a sloppy block's function declarations to the enclosing
    /// function's variable of the same name.
    fn annex_b(&mut self, body: &[Stmt], scope: ScopeId) {
        if self.strict {
            return;
        }
        for stmt in body {
            if let StmtKind::Function(f) = &stmt.kind
                && let Some(name) = &f.self_name
                && !f.is_async
                && !f.is_generator
            {
                let func = self.func_of(scope);
                if self.is_top_level(func) {
                    self.out.annex_b.push((name.id, u32::MAX));
                    continue;
                }
                if let Some(d) = self.out.scopes[func as usize].decls.iter().copied().find(|&d| self.out.decls[d as usize].name == name.name) {
                    self.out.annex_b.push((name.id, d));
                }
            }
        }
    }

    fn statement(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Expr(e) | StmtKind::Throw(e) => self.expr(e),
            StmtKind::Var(_, list) => {
                for (target, init) in list {
                    self.target(target, true);
                    if let Some(init) = init {
                        self.expr(init);
                    }
                }
            }
            StmtKind::Function(f) => {
                self.declared[f.scope as usize] = true;
                self.function(f)
            }
            StmtKind::Class(c) => self.class(c),
            StmtKind::Return(e) => {
                if let Some(e) = e {
                    self.expr(e);
                }
            }
            StmtKind::If(test, a, b) => {
                self.expr(test);
                self.statement(a);
                if let Some(b) = b {
                    self.statement(b);
                }
            }
            StmtKind::Block(b) => self.block_scope(&b.body, b.scope),
            StmtKind::While(test, body) => {
                self.expr(test);
                self.statement(body);
            }
            StmtKind::DoWhile(body, test) => {
                self.statement(body);
                self.expr(test);
            }
            StmtKind::For { init, test, update, body, scope } => {
                self.enter(*scope);
                if let Some(ForInit::Var(kind @ (VarKind::Let | VarKind::Const), list)) = init {
                    let kind = if *kind == VarKind::Let { DeclKind::Let } else { DeclKind::Const };
                    for (target, _) in list {
                        let mut names = Vec::new();
                        bound_names(target, &mut names);
                        for n in names {
                            self.declare(*scope, n, kind);
                        }
                    }
                }
                match init {
                    Some(ForInit::Var(_, list)) => {
                        for (target, value) in list {
                            self.target(target, true);
                            if let Some(v) = value {
                                self.expr(v);
                            }
                        }
                    }
                    Some(ForInit::Expr(e)) => self.expr(e),
                    None => {}
                }
                if let Some(t) = test {
                    self.expr(t);
                }
                if let Some(u) = update {
                    self.expr(u);
                }
                self.statement(body);
                self.leave();
            }
            StmtKind::ForIn { left, right, body, scope } | StmtKind::ForOf { left, right, body, scope, .. } => {
                self.enter(*scope);
                if let ForLeft::Declare(kind @ (VarKind::Let | VarKind::Const), target) = left {
                    let kind = if *kind == VarKind::Let { DeclKind::Let } else { DeclKind::Const };
                    let mut names = Vec::new();
                    bound_names(target, &mut names);
                    for n in names {
                        self.declare(*scope, n, kind);
                    }
                }
                self.expr(right);
                match left {
                    ForLeft::Declare(_, target) => self.target(target, true),
                    ForLeft::Target(target) => self.target(target, false),
                }
                self.statement(body);
                self.leave();
            }
            StmtKind::Break(_) | StmtKind::Continue(_) | StmtKind::Debugger | StmtKind::Empty => {}
            StmtKind::Try(block, catch, finally) => {
                self.block_scope(&block.body, block.scope);
                if let Some(c) = catch {
                    self.enter(c.scope);
                    if let Some(param) = &c.param {
                        let mut names = Vec::new();
                        bound_names(param, &mut names);
                        for n in names {
                            self.declare(c.scope, n, DeclKind::Catch);
                        }
                        self.target(param, true);
                    }
                    self.block_scope(&c.body.body, c.body.scope);
                    self.leave();
                }
                if let Some(f) = finally {
                    self.block_scope(&f.body, f.scope);
                }
            }
            StmtKind::Switch(value, scope, cases) => {
                self.expr(value);
                self.enter(*scope);
                for (_, body) in cases {
                    self.declare_lexical(body, *scope);
                    self.annex_b(body, *scope);
                }
                for (test, body) in cases {
                    if let Some(t) = test {
                        self.expr(t);
                    }
                    self.statements(body);
                }
                self.leave();
            }
            StmtKind::Labeled(_, body) => self.statement(body),
            StmtKind::With(object, body, scope) => {
                self.expr(object);
                self.enter(*scope);
                self.declare_hidden(*scope, "%with", DeclKind::With);
                self.statement(body);
                self.leave();
            }
            StmtKind::Import(_) => {}
            StmtKind::Export(decl) => match decl {
                ExportDecl::Decl(inner) => self.statement(inner),
                ExportDecl::Default(inner, _) => {
                    if let StmtKind::Function(f) = &inner.kind {
                        self.declared[f.scope as usize] = true;
                    }
                    self.statement(inner)
                }
                ExportDecl::Named(names, from) => {
                    if from.is_none() {
                        // `export { a }` refers to a's declaration.
                        for (local, _) in names {
                            let _ = local;
                        }
                    }
                }
                ExportDecl::All(..) => {}
            },
        }
    }

    /// A pattern; `declaring` when it declares (its names are declared
    /// already), else it assigns (its names are uses).
    fn target(&mut self, target: &Target, declaring: bool) {
        match target {
            Target::Ident(id) => {
                if !declaring || self.out.refs[id.id as usize] == Ref::None {
                    self.reference(id);
                }
            }
            Target::Member(e) => self.expr(e),
            Target::Object(props, rest) => {
                for p in props {
                    if let PropName::Computed(e) = &p.key {
                        self.expr(e);
                    }
                    self.target(&p.value, declaring);
                    if let Some(d) = &p.default {
                        self.expr(d);
                    }
                }
                if let Some(r) = rest {
                    self.target(r, declaring);
                }
            }
            Target::Array(items, rest) => {
                for elem in items.iter().flatten() {
                    self.target(&elem.target, declaring);
                    if let Some(d) = &elem.default {
                        self.expr(d);
                    }
                }
                if let Some(r) = rest {
                    self.target(r, declaring);
                }
            }
        }
    }

    fn function(&mut self, f: &Function) {
        let saved_strict = self.strict;
        self.strict = f.strict;
        let scope = f.scope;
        self.enter(scope);
        if f.kind == FuncKind::Arrow {
            self.arrow[scope as usize] = true;
        }
        // Parameters, then vars, then the body's lexical declarations.
        for p in &f.params {
            let mut names = Vec::new();
            bound_names(&p.target, &mut names);
            for n in names {
                self.declare(scope, n, DeclKind::Param);
            }
        }
        if let Some(rest) = &f.rest {
            let mut names = Vec::new();
            bound_names(rest, &mut names);
            for n in names {
                self.declare(scope, n, DeclKind::Param);
            }
        }
        let mut vars = Vec::new();
        self.collect_vars(&f.body, true, &mut vars);
        for (id, _) in vars {
            self.declare(scope, id, DeclKind::Var);
        }
        self.declare_lexical(&f.body, scope);
        // A function expression's own name, if nothing in it has that
        // name.
        if f.kind != FuncKind::Arrow
            && let Some(name) = &f.self_name
            && !self.declared_in_stmt_context(f)
        {
            let exists = self.out.scopes[scope as usize].decls.iter().any(|&d| self.out.decls[d as usize].name == name.name);
            if !exists {
                self.declare(scope, name, DeclKind::SelfName);
            }
        }
        for p in &f.params {
            self.target(&p.target, true);
            if let Some(d) = &p.default {
                self.expr(d);
            }
        }
        if let Some(rest) = &f.rest {
            self.target(rest, true);
        }
        self.statements(&f.body);
        if let Some(e) = &f.expr_body {
            self.expr(e);
        }
        self.leave();
        self.strict = saved_strict;
    }

    /// Function declarations name a variable outside, not inside.
    fn declared_in_stmt_context(&self, f: &Function) -> bool {
        self.declared[f.scope as usize]
    }

    fn class(&mut self, c: &Class) {
        let saved_strict = self.strict;
        self.strict = true;
        self.enter(c.scope);
        if let Some(name) = &c.name {
            self.declare_hidden(c.scope, name.name.as_str(), DeclKind::ClassName);
        }
        if let Some(e) = &c.extends {
            self.expr(e);
        }
        for m in &c.members {
            match m {
                ClassMember::Method { key, func, .. } => {
                    if let PropName::Computed(e) = key {
                        self.expr(e);
                    }
                    self.function(func);
                }
                ClassMember::Field { key, .. } => {
                    if let PropName::Computed(e) = key {
                        self.expr(e);
                    }
                }
                ClassMember::StaticBlock(_) => {}
            }
        }
        if let Some(ctor) = &c.constructor {
            self.function(ctor);
        }
        // Field values and static blocks run in functions of their own.
        if let Some(init) = &c.instance_init {
            self.enter(init.scope);
            for m in &c.members {
                if let ClassMember::Field { is_static: false, value: Some(v), .. } = m {
                    self.expr(v);
                }
            }
            self.leave();
        }
        if let Some(init) = &c.static_init {
            self.enter(init.scope);
            for m in &c.members {
                match m {
                    ClassMember::Field { is_static: true, value: Some(v), .. } => self.expr(v),
                    ClassMember::StaticBlock(body) => {
                        let mut vars = Vec::new();
                        self.collect_vars(body, true, &mut vars);
                        for (id, _) in vars {
                            self.declare(init.scope, id, DeclKind::Var);
                        }
                        self.declare_lexical(body, init.scope);
                        self.statements(body);
                    }
                    _ => {}
                }
            }
            self.leave();
        }
        self.leave();
        self.strict = saved_strict;
    }

    fn prop_name(&mut self, key: &PropName) {
        if let PropName::Computed(e) = key {
            self.expr(e);
        }
    }

    fn items(&mut self, items: &[Item]) {
        for item in items {
            match item {
                Item::Expr(e) | Item::Spread(e) => self.expr(e),
                Item::Hole => {}
            }
        }
    }

    fn mark_this(&mut self) {
        let func = self.func_of(self.current());
        self.out.funcs[func as usize].uses_this = true;
    }

    fn expr(&mut self, e: &Expr) {
        match e {
            Expr::Num(_) | Expr::Str(_) | Expr::BigInt(_) | Expr::Bool(_) | Expr::Null | Expr::Regex(..) | Expr::NewTarget | Expr::ImportMeta => {}
            Expr::This | Expr::Super => self.mark_this(),
            Expr::Template(t) => {
                for e in &t.exprs {
                    self.expr(e);
                }
            }
            Expr::Tagged(tag, t) => {
                self.expr(tag);
                for e in &t.exprs {
                    self.expr(e);
                }
            }
            Expr::Ident(id) => self.reference(id),
            Expr::Array(items) => self.items(items),
            Expr::Object(props) => {
                for p in props {
                    match p {
                        Prop::Value(key, value) => {
                            self.prop_name(key);
                            self.expr(value);
                        }
                        Prop::Shorthand(id) => self.reference(id),
                        Prop::CoverInit(id, value) => {
                            self.reference(id);
                            self.expr(value);
                        }
                        Prop::Method(key, f, _) => {
                            self.prop_name(key);
                            self.function(f);
                        }
                        Prop::Spread(e) | Prop::Proto(e) => self.expr(e),
                    }
                }
            }
            Expr::Function(f) => self.function(f),
            Expr::Class(c) => self.class(c),
            Expr::Unary(_, e) | Expr::Await(e) | Expr::Import(e) | Expr::Chain(e) | Expr::Paren(e) => self.expr(e),
            Expr::PrivateIn(_, e) => self.expr(e),
            Expr::Update { target, .. } => self.expr(target),
            Expr::Binary(_, a, b) | Expr::Logical(_, a, b) => {
                self.expr(a);
                self.expr(b);
            }
            Expr::Assign(_, target, value) => {
                self.target(target, false);
                self.expr(value);
            }
            Expr::Cond(a, b, c) => {
                self.expr(a);
                self.expr(b);
                self.expr(c);
            }
            Expr::Call(callee, args, _) => {
                if let Expr::Ident(id) = &**callee
                    && id.name.as_str() == "eval"
                {
                    let func = self.func_of(self.current());
                    self.out.funcs[func as usize].has_eval = true;
                }
                if let Expr::Super = &**callee {
                    self.mark_this();
                } else {
                    self.expr(callee);
                }
                self.items(args);
            }
            Expr::New(callee, args) => {
                self.expr(callee);
                self.items(args);
            }
            Expr::Member(object, member, _) => {
                self.expr(object);
                if let Member::Computed(k) = member {
                    self.expr(k);
                }
            }
            Expr::Seq(list) => {
                for e in list {
                    self.expr(e);
                }
            }
            Expr::Yield(arg, _) => {
                if let Some(a) = arg {
                    self.expr(a);
                }
            }
            Expr::ArrowParams(list, rest) => {
                for e in list {
                    self.expr(e);
                }
                if let Some(r) = rest {
                    self.expr(r);
                }
            }
        }
    }
}
