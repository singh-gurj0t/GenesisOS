//! Early errors checked once a script or module has been read: names
//! declared twice where that isn't allowed (`let x; var x;`,
//! `{ function f() {} let f; }`, `function f(a) { let a; }`), parameters
//! named twice where they mustn't be, private names declared twice, and a
//! module's exports (named twice, or naming nothing).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ast::*;
use crate::parser::bound_names;

type Checked = Result<(), String>;

pub fn check(program: &Program) -> Checked {
    let mut c = Checker { strict: program.strict };
    let top = if program.is_module { Top::Module } else { Top::Script };
    let list: Vec<&Stmt> = program.body.iter().collect();
    c.scope(&list, top, &[])?;
    c.stmts(&program.body)?;
    if program.is_module {
        module(&program.body)?;
    }
    Ok(())
}

/// What a statement list is the body of.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Top {
    Script,
    Module,
    /// A function's body or a class's static block: its functions are
    /// its variables.
    Function,
    /// A block or a switch's cases: its functions are like `let`s.
    Block,
}

fn redeclared(line: u32, name: &str) -> String {
    format!("line {line}: Identifier '{name}' has already been declared")
}

/// The names a pattern declares.
fn names_of(target: &Target) -> Vec<&str> {
    let mut ids = Vec::new();
    bound_names(target, &mut ids);
    ids.into_iter().map(|i| i.name.as_str()).collect()
}

/// A labeled statement's innermost body (`a: b: function f() {}`).
fn unlabel(mut s: &Stmt) -> &Stmt {
    while let StmtKind::Labeled(_, body) = &s.kind {
        s = body;
    }
    s
}

/// A statement list's lexical declarations: (name, line, whether it's a
/// plain function, which sloppy blocks may declare twice).
fn lexical<'a>(list: &[&'a Stmt], top: Top, out: &mut Vec<(&'a str, u32, bool)>) {
    for &s in list {
        lexical_stmt(s, top, out);
    }
}

fn lexical_stmt<'a>(s: &'a Stmt, top: Top, out: &mut Vec<(&'a str, u32, bool)>) {
    match &unlabel(s).kind {
        StmtKind::Var(VarKind::Let | VarKind::Const, decls) => {
            for (t, _) in decls {
                out.extend(names_of(t).into_iter().map(|n| (n, s.line, false)));
            }
        }
        StmtKind::Class(c) => {
            if let Some(n) = &c.name {
                out.push((n.name.as_str(), s.line, false));
            }
        }
        StmtKind::Function(f) if matches!(top, Top::Block | Top::Module) => {
            if let Some(n) = &f.self_name {
                out.push((n.name.as_str(), s.line, !f.is_async && !f.is_generator));
            }
        }
        StmtKind::Import(d) => {
            for id in d.default.iter().chain(d.namespace.iter()).chain(d.named.iter().map(|(_, id)| id)) {
                out.push((id.name.as_str(), s.line, false));
            }
        }
        StmtKind::Export(ExportDecl::Decl(d)) => lexical_stmt(d, top, out),
        StmtKind::Export(ExportDecl::Default(d, _)) => match &d.kind {
            StmtKind::Function(f) => {
                if let Some(n) = &f.self_name {
                    out.push((n.name.as_str(), s.line, false));
                }
            }
            StmtKind::Class(c) => {
                if let Some(n) = &c.name {
                    out.push((n.name.as_str(), s.line, false));
                }
            }
            _ => {}
        },
        _ => {}
    }
}

/// A statement list's `var` declarations (and, at a function's or
/// script's top, its functions): (name, line, whether it's a for-of's).
fn vars<'a>(list: &[&'a Stmt], top: Top, out: &mut Vec<(&'a str, u32, bool)>) {
    for &s in list {
        var_stmt(s, out);
        if matches!(top, Top::Function | Top::Script)
            && let StmtKind::Function(f) = &unlabel(s).kind
            && let Some(n) = &f.self_name
        {
            out.push((n.name.as_str(), s.line, false));
        }
    }
}

fn var_stmt<'a>(s: &'a Stmt, out: &mut Vec<(&'a str, u32, bool)>) {
    let line = s.line;
    match &s.kind {
        StmtKind::Var(VarKind::Var, decls) => {
            for (t, _) in decls {
                out.extend(names_of(t).into_iter().map(|n| (n, line, false)));
            }
        }
        StmtKind::If(_, a, b) => {
            var_stmt(a, out);
            if let Some(b) = b {
                var_stmt(b, out);
            }
        }
        StmtKind::Block(b) => b.body.iter().for_each(|s| var_stmt(s, out)),
        StmtKind::While(_, b) | StmtKind::DoWhile(b, _) | StmtKind::With(_, b, _) | StmtKind::Labeled(_, b) => var_stmt(b, out),
        StmtKind::For { init, body, .. } => {
            if let Some(ForInit::Var(VarKind::Var, decls)) = init {
                for (t, _) in decls {
                    out.extend(names_of(t).into_iter().map(|n| (n, line, false)));
                }
            }
            var_stmt(body, out);
        }
        StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
            if let ForLeft::Declare(VarKind::Var, t) = left {
                let of = matches!(s.kind, StmtKind::ForOf { .. });
                out.extend(names_of(t).into_iter().map(|n| (n, line, of)));
            }
            var_stmt(body, out);
        }
        StmtKind::Try(b, c, f) => {
            b.body.iter().for_each(|s| var_stmt(s, out));
            if let Some(c) = c {
                c.body.body.iter().for_each(|s| var_stmt(s, out));
            }
            if let Some(f) = f {
                f.body.iter().for_each(|s| var_stmt(s, out));
            }
        }
        StmtKind::Switch(_, _, cases) => {
            for (_, body) in cases {
                body.iter().for_each(|s| var_stmt(s, out));
            }
        }
        StmtKind::Export(ExportDecl::Decl(d)) => var_stmt(d, out),
        _ => {}
    }
}

/// Names declared more than once in `names`, if any.
fn duplicate<'a>(names: &[&'a str]) -> Option<&'a str> {
    let mut seen = BTreeMap::new();
    for &n in names {
        if seen.insert(n, ()).is_some() {
            return Some(n);
        }
    }
    None
}

struct Checker {
    strict: bool,
}

impl Checker {
    /// Checks one scope's declarations: lexical names declared twice, or
    /// also as `var`s or parameters.
    fn scope(&self, list: &[&Stmt], top: Top, params: &[&str]) -> Checked {
        let mut lex = Vec::new();
        lexical(list, top, &mut lex);
        if lex.is_empty() {
            return Ok(());
        }
        let mut seen: BTreeMap<&str, bool> = BTreeMap::new();
        for &(name, line, plain) in &lex {
            if let Some(&prev_plain) = seen.get(name) {
                // Sloppy blocks may declare a plain function twice.
                let allowed = !self.strict && top == Top::Block && plain && prev_plain;
                if !allowed {
                    return Err(redeclared(line, name));
                }
            }
            seen.insert(name, plain);
            if params.contains(&name) {
                return Err(redeclared(line, name));
            }
        }
        let mut vs = Vec::new();
        vars(list, top, &mut vs);
        for (name, line, _) in vs {
            if seen.contains_key(name) {
                return Err(redeclared(line, name));
            }
        }
        Ok(())
    }

    fn block(&mut self, body: &[Stmt]) -> Checked {
        let list: Vec<&Stmt> = body.iter().collect();
        self.scope(&list, Top::Block, &[])?;
        self.stmts(body)
    }

    fn stmts(&mut self, list: &[Stmt]) -> Checked {
        for s in list {
            self.stmt(s)?;
        }
        Ok(())
    }

    /// A loop's `let`/`const` names: not twice, and not also a `var` in
    /// its body.
    fn loop_names(&self, names: &[&str], body: &Stmt, line: u32) -> Checked {
        if let Some(n) = duplicate(names) {
            return Err(redeclared(line, n));
        }
        if names.contains(&"let") {
            return Err(format!("line {line}: let can't be a let's name"));
        }
        let mut vs = Vec::new();
        var_stmt(body, &mut vs);
        for (n, line, _) in vs {
            if names.contains(&n) {
                return Err(redeclared(line, n));
            }
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> Checked {
        match &s.kind {
            StmtKind::Expr(e) | StmtKind::Throw(e) => self.expr(e),
            StmtKind::Var(_, decls) => {
                for (t, init) in decls {
                    self.target(t)?;
                    if let Some(e) = init {
                        self.expr(e)?;
                    }
                }
                Ok(())
            }
            StmtKind::Function(f) => self.function(f),
            StmtKind::Class(c) => self.class(c),
            StmtKind::Return(e) => e.as_ref().map_or(Ok(()), |e| self.expr(e)),
            StmtKind::If(e, a, b) => {
                self.expr(e)?;
                self.stmt(a)?;
                b.as_ref().map_or(Ok(()), |b| self.stmt(b))
            }
            StmtKind::Block(b) => self.block(&b.body),
            StmtKind::While(e, b) | StmtKind::DoWhile(b, e) | StmtKind::With(e, b, _) => {
                self.expr(e)?;
                self.stmt(b)
            }
            StmtKind::For { init, test, update, body, .. } => {
                match init {
                    Some(ForInit::Var(kind, decls)) => {
                        if *kind != VarKind::Var {
                            let names: Vec<&str> = decls.iter().flat_map(|(t, _)| names_of(t)).collect();
                            self.loop_names(&names, body, s.line)?;
                        }
                        for (t, init) in decls {
                            self.target(t)?;
                            if let Some(e) = init {
                                self.expr(e)?;
                            }
                        }
                    }
                    Some(ForInit::Expr(e)) => self.expr(e)?,
                    None => {}
                }
                for e in test.iter().chain(update.iter()) {
                    self.expr(e)?;
                }
                self.stmt(body)
            }
            StmtKind::ForIn { left, right, body, .. } | StmtKind::ForOf { left, right, body, .. } => {
                match left {
                    ForLeft::Declare(kind, t) => {
                        if *kind != VarKind::Var {
                            self.loop_names(&names_of(t), body, s.line)?;
                        }
                        self.target(t)?;
                    }
                    ForLeft::Target(t) => self.target(t)?,
                }
                self.expr(right)?;
                self.stmt(body)
            }
            StmtKind::Break(_) | StmtKind::Continue(_) | StmtKind::Debugger | StmtKind::Empty | StmtKind::Import(_) => Ok(()),
            StmtKind::Try(b, c, f) => {
                self.block(&b.body)?;
                if let Some(c) = c {
                    if let Some(p) = &c.param {
                        let names = names_of(p);
                        if let Some(n) = duplicate(&names) {
                            return Err(redeclared(s.line, n));
                        }
                        // Not also a lexical name in the block, nor a
                        // for-of's `var` (other `var`s may share it).
                        let list: Vec<&Stmt> = c.body.body.iter().collect();
                        let mut lex = Vec::new();
                        lexical(&list, Top::Block, &mut lex);
                        let mut vs = Vec::new();
                        vars(&list, Top::Block, &mut vs);
                        for (n, line, _) in lex.into_iter().chain(vs.into_iter().filter(|v| v.2)) {
                            if names.contains(&n) {
                                return Err(redeclared(line, n));
                            }
                        }
                        self.target(p)?;
                    }
                    self.block(&c.body.body)?;
                }
                if let Some(f) = f {
                    self.block(&f.body)?;
                }
                Ok(())
            }
            StmtKind::Switch(e, _, cases) => {
                self.expr(e)?;
                let list: Vec<&Stmt> = cases.iter().flat_map(|(_, body)| body.iter()).collect();
                self.scope(&list, Top::Block, &[])?;
                for (test, body) in cases {
                    if let Some(t) = test {
                        self.expr(t)?;
                    }
                    self.stmts(body)?;
                }
                Ok(())
            }
            StmtKind::Labeled(_, b) => self.stmt(b),
            StmtKind::Export(ExportDecl::Decl(d)) | StmtKind::Export(ExportDecl::Default(d, _)) => self.stmt(d),
            StmtKind::Export(_) => Ok(()),
        }
    }

    fn function(&mut self, f: &Function) -> Checked {
        let saved = self.strict;
        self.strict = f.strict;
        let mut params: Vec<&str> = f.params.iter().flat_map(|p| names_of(&p.target)).collect();
        if let Some(r) = &f.rest {
            params.extend(names_of(r));
        }
        // Parameters may be named twice only in sloppy functions with
        // plain parameter lists.
        let strict_params = self.strict || !f.simple_params || !matches!(f.kind, FuncKind::Normal);
        if strict_params && let Some(n) = duplicate(&params) {
            self.strict = saved;
            return Err(format!("line {}: Duplicate parameter name '{n}' not allowed in this context", f.line));
        }
        let r = self.function_inner(f, &params);
        self.strict = saved;
        r
    }

    fn function_inner(&mut self, f: &Function, params: &[&str]) -> Checked {
        let list: Vec<&Stmt> = f.body.iter().collect();
        self.scope(&list, Top::Function, params)?;
        for p in &f.params {
            self.target(&p.target)?;
            if let Some(d) = &p.default {
                self.expr(d)?;
            }
        }
        if let Some(r) = &f.rest {
            self.target(r)?;
        }
        if let Some(e) = &f.expr_body {
            self.expr(e)?;
        }
        self.stmts(&f.body)
    }

    fn class(&mut self, c: &Class) -> Checked {
        let saved = self.strict;
        self.strict = true;
        let r = self.class_inner(c);
        self.strict = saved;
        r
    }

    fn class_inner(&mut self, c: &Class) -> Checked {
        if let Some(e) = &c.extends {
            self.expr(e)?;
        }
        if let Some(f) = &c.constructor {
            self.function(f)?;
        }
        // Private names: once each, but for a getter and setter pair.
        let mut privates: BTreeMap<&str, (bool, u8)> = BTreeMap::new();
        for m in &c.members {
            let (key, is_static, kind) = match m {
                ClassMember::Method { is_static, key, kind, .. } => (key, *is_static, match kind {
                    MethodKind::Getter => 1,
                    MethodKind::Setter => 2,
                    MethodKind::Method => 3,
                }),
                ClassMember::Field { is_static, key, .. } => (key, *is_static, 3),
                ClassMember::StaticBlock(_) => continue,
            };
            if let PropName::Private(n) = key {
                if n.as_str() == "constructor" {
                    return Err(String::from("Classes may not have a private field named '#constructor'"));
                }
                match privates.get_mut(n.as_str()) {
                    None => {
                        privates.insert(n.as_str(), (is_static, kind));
                    }
                    Some((s, k)) if *s == is_static && ((*k == 1 && kind == 2) || (*k == 2 && kind == 1)) => *k = 3,
                    Some(_) => return Err(format!("Identifier '#{n}' has already been declared")),
                }
            }
        }
        for m in &c.members {
            match m {
                ClassMember::Method { key, func, .. } => {
                    self.prop_name(key)?;
                    self.function(func)?;
                }
                ClassMember::Field { key, value, .. } => {
                    self.prop_name(key)?;
                    if let Some(v) = value {
                        self.expr(v)?;
                    }
                }
                ClassMember::StaticBlock(body) => {
                    let list: Vec<&Stmt> = body.iter().collect();
                    self.scope(&list, Top::Function, &[])?;
                    self.stmts(body)?;
                }
            }
        }
        Ok(())
    }

    fn prop_name(&mut self, key: &PropName) -> Checked {
        match key {
            PropName::Computed(e) => self.expr(e),
            _ => Ok(()),
        }
    }

    fn target(&mut self, t: &Target) -> Checked {
        match t {
            Target::Ident(_) => Ok(()),
            Target::Member(e) => self.expr(e),
            Target::Object(props, rest) => {
                for p in props {
                    self.prop_name(&p.key)?;
                    self.target(&p.value)?;
                    if let Some(d) = &p.default {
                        self.expr(d)?;
                    }
                }
                rest.as_ref().map_or(Ok(()), |r| self.target(r))
            }
            Target::Array(items, rest) => {
                for el in items.iter().flatten() {
                    self.target(&el.target)?;
                    if let Some(d) = &el.default {
                        self.expr(d)?;
                    }
                }
                rest.as_ref().map_or(Ok(()), |r| self.target(r))
            }
        }
    }

    fn items(&mut self, items: &[Item]) -> Checked {
        for it in items {
            if let Item::Expr(e) | Item::Spread(e) = it {
                self.expr(e)?;
            }
        }
        Ok(())
    }

    fn expr(&mut self, e: &Expr) -> Checked {
        match e {
            Expr::Num(_) | Expr::Str(_) | Expr::BigInt(_) | Expr::Bool(_) | Expr::Null | Expr::Regex(_) | Expr::Ident(_) | Expr::This | Expr::Super | Expr::NewTarget | Expr::ImportMeta => Ok(()),
            Expr::Template(t) => t.exprs.iter().try_for_each(|e| self.expr(e)),
            Expr::Tagged(tag, t) => {
                self.expr(tag)?;
                t.exprs.iter().try_for_each(|e| self.expr(e))
            }
            Expr::Array(items) => self.items(items),
            Expr::Object(props) => {
                for p in props {
                    match p {
                        Prop::Value(k, v) => {
                            self.prop_name(k)?;
                            self.expr(v)?;
                        }
                        Prop::Shorthand(_) => {}
                        Prop::CoverInit(_, v) | Prop::Spread(v) | Prop::Proto(v) => self.expr(v)?,
                        Prop::Method(k, f, _) => {
                            self.prop_name(k)?;
                            self.function(f)?;
                        }
                    }
                }
                Ok(())
            }
            Expr::Function(f) => self.function(f),
            Expr::Class(c) => self.class(c),
            Expr::Unary(_, a) | Expr::Await(a) | Expr::Import(a) | Expr::PrivateIn(_, a) | Expr::Paren(a) | Expr::Chain(a) => self.expr(a),
            Expr::Update { target, .. } => self.expr(target),
            Expr::Binary(_, a, b) | Expr::Logical(_, a, b) => {
                self.expr(a)?;
                self.expr(b)
            }
            Expr::Assign(_, t, v) => {
                self.target(t)?;
                self.expr(v)
            }
            Expr::Cond(a, b, c) => {
                self.expr(a)?;
                self.expr(b)?;
                self.expr(c)
            }
            Expr::Call(f, args, _) | Expr::New(f, args) => {
                self.expr(f)?;
                self.items(args)
            }
            Expr::Member(o, m, _) => {
                self.expr(o)?;
                match m {
                    Member::Computed(k) => self.expr(k),
                    _ => Ok(()),
                }
            }
            Expr::Seq(list) => list.iter().try_for_each(|e| self.expr(e)),
            Expr::Yield(a, _) => a.as_ref().map_or(Ok(()), |a| self.expr(a)),
            Expr::ArrowParams(list, rest) => {
                list.iter().try_for_each(|e| self.expr(e))?;
                rest.as_ref().map_or(Ok(()), |r| self.expr(r))
            }
        }
    }
}

/// A module's exports: each name once, and local names declared.
fn module(body: &[Stmt]) -> Checked {
    let mut exported: Vec<(&str, u32)> = Vec::new();
    let mut locals: Vec<(&str, u32)> = Vec::new();
    for s in body {
        let StmtKind::Export(d) = &s.kind else { continue };
        match d {
            ExportDecl::Decl(d) => {
                let mut names = Vec::new();
                lexical_stmt(d, Top::Module, &mut names);
                var_stmt(d, &mut names);
                exported.extend(names.into_iter().map(|(n, l, _)| (n, l)));
            }
            ExportDecl::Default(..) => exported.push(("default", s.line)),
            ExportDecl::Named(list, from) => {
                for (local, name) in list {
                    exported.push((name.as_str(), s.line));
                    if from.is_none() {
                        locals.push((local.as_str(), s.line));
                    }
                }
            }
            ExportDecl::All(_, Some(ns)) => exported.push((ns.as_str(), s.line)),
            ExportDecl::All(_, None) => {}
        }
    }
    let mut seen = BTreeMap::new();
    for (n, line) in exported {
        if seen.insert(n, ()).is_some() {
            return Err(format!("line {line}: Duplicate export of '{n}'"));
        }
    }
    if !locals.is_empty() {
        let list: Vec<&Stmt> = body.iter().collect();
        let mut declared = Vec::new();
        lexical(&list, Top::Module, &mut declared);
        vars(&list, Top::Module, &mut declared);
        let declared: BTreeMap<&str, ()> = declared.into_iter().map(|(n, _, _)| (n, ())).collect();
        for (n, line) in locals {
            if !declared.contains_key(n) {
                return Err(format!("line {line}: Export '{n}' is not defined in module"));
            }
        }
    }
    Ok(())
}
