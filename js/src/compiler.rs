//! Compiling a script's tree into bytecode ([`crate::bytecode`]): each
//! function becomes a `FunctionCode`; variables no closure needs get
//! registers, the others slots in environments (as [`crate::resolve`]
//! worked out); jumps out of loops and `try` blocks go through `finally`
//! blocks, close iterators and leave environments on the way.

use alloc::boxed::Box;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::ast::*;
use crate::bytecode::*;
use crate::resolve::{DeclKind, Ref, Resolution};
use crate::string::JsStr;
use crate::value::{PropKey, Value};

pub type Compiled<T> = Result<T, String>;

#[derive(Clone, Copy, Debug)]
enum Place {
    None,
    Reg(Reg),
    Env { scope: ScopeId, slot: u16 },
}

/// A jump out of nested statements.
#[derive(Clone, Copy)]
enum Exit {
    Break(usize),
    Continue(usize),
    Return,
}

enum Control {
    Loop { labels: Vec<JsStr>, breaks: Vec<usize>, continues: Vec<usize>, iter: Option<Reg> },
    /// A labelled statement that isn't a loop (`break label` leaves it).
    Label { label: JsStr, breaks: Vec<usize> },
    Switch { breaks: Vec<usize> },
    /// A `try` with a catch handler active.
    Try,
    /// A `try ... finally`: jumps out go through the finally block first.
    Finally { kind: Reg, value: Reg, starts: Vec<usize>, pending: Vec<(i32, Exit)> },
    /// An environment pushed (leaving pops it).
    Env,
}

/// `kind` values for a finally block: how the try block ended.
const FINALLY_NORMAL: i32 = 0;
const FINALLY_THROW: i32 = 1;
const FINALLY_RETURN: i32 = 2;

struct ClassScope {
    privates: Vec<(JsStr, ScopeId, u16)>,
}

struct FuncState {
    ops: Vec<Op>,
    consts: Vec<Value>,
    ics: Vec<Ic>,
    funcs: Vec<Rc<FunctionCode>>,
    regexes: Vec<Rc<crate::regex::Regex>>,
    templates: Vec<(Vec<Option<JsStr>>, Vec<JsStr>, RefCell<Option<crate::value::Obj>>)>,
    next_reg: u16,
    max_reg: u16,
    control: Vec<Control>,
    lines: Vec<(u32, u32)>,
    completion: Option<Reg>,
    flags: u32,
    scope: ScopeId,
    /// Where this function's environments start in `Compiler::envs`.
    env_base: usize,
    is_async: bool,
    is_generator: bool,
}

pub struct Compiler<'a> {
    res: &'a Resolution,
    source: Option<Rc<Source>>,
    place: Vec<Place>,
    /// The scopes whose environments are pushed, innermost last (across
    /// the functions being compiled, so closures can reach outer ones).
    envs: Vec<ScopeId>,
    /// Each scope's environment size so far.
    env_size: Vec<u16>,
    fs: Vec<FuncState>,
    classes: Vec<ClassScope>,
    module: Option<&'a mut crate::module::ModuleInfo>,
    /// Imports' local names, for modules: decl → import number.
    imports: Vec<(u32, u32, bool)>,
    /// The top-level lets and consts of scripts (this one's included),
    /// with their slots: (name, slot, const).
    lex_slots: Vec<(JsStr, u32, bool)>,
    lex_index: crate::hashindex::HashIndex,
}

impl<'a> Compiler<'a> {
    pub fn new(res: &'a Resolution, source: Option<Rc<Source>>) -> Compiler<'a> {
        Compiler {
            res,
            source,
            place: vec![Place::None; res.decls.len()],
            envs: Vec::new(),
            env_size: vec![0; res.scopes.len()],
            fs: Vec::new(),
            classes: Vec::new(),
            module: None,
            imports: Vec::new(),
            lex_slots: Vec::new(),
            lex_index: crate::hashindex::HashIndex::new(),
        }
    }

    /// Tells the compiler where scripts' top-level lets and consts are.
    pub fn with_lex_slots(mut self, slots: Vec<(JsStr, u32, bool)>) -> Compiler<'a> {
        for (i, (name, ..)) in slots.iter().enumerate() {
            self.lex_index.insert(name.hash(), i as u32);
        }
        self.lex_slots = slots;
        self
    }

    fn lex_slot(&self, name: &JsStr) -> Option<(u32, bool)> {
        let at = self.lex_index.find(name.hash(), |i| self.lex_slots[i as usize].0 == *name)?;
        let (_, slot, constant) = &self.lex_slots[at as usize];
        Some((*slot, *constant))
    }

    pub fn with_module(mut self, info: &'a mut crate::module::ModuleInfo) -> Compiler<'a> {
        self.module = Some(info);
        self
    }

    fn f(&mut self) -> &mut FuncState {
        self.fs.last_mut().unwrap()
    }

    // Emitting.

    fn emit(&mut self, op: Op) -> usize {
        let f = self.f();
        f.ops.push(op);
        f.ops.len() - 1
    }

    fn here(&mut self) -> u32 {
        self.f().ops.len() as u32
    }

    /// Points the jump at `at` here.
    fn patch(&mut self, at: usize) {
        let to = self.here();
        self.patch_to(at, to);
    }

    fn patch_to(&mut self, at: usize, target: u32) {
        let op = &mut self.f().ops[at];
        match op {
            Op::Jump { to }
            | Op::JumpIf { to, .. }
            | Op::JumpIfNot { to, .. }
            | Op::JumpIfNullish { to, .. }
            | Op::JumpIfNotNullish { to, .. }
            | Op::JumpIfUndefined { to, .. }
            | Op::JumpIfNotUndefined { to, .. }
            | Op::JumpIfNotCompare { to, .. }
            | Op::JumpIfNotCompareInt { to, .. }
            | Op::JumpIfCompare { to, .. }
            | Op::JumpIfCompareInt { to, .. }
            | Op::JumpIfInt { to, .. }
            | Op::JumpIfHas { to, .. } => *to = target,
            Op::IterNext { done, .. } | Op::ForInNext { done, .. } | Op::IterResult { done, .. } => *done = target,
            Op::TryStart { handler, .. } => *handler = target,
            _ => panic!("not a jump"),
        }
    }

    fn jump(&mut self) -> usize {
        self.emit(Op::Jump { to: 0 })
    }

    fn line(&mut self, line: u32) {
        let at = self.here();
        let f = self.f();
        if line != 0 && f.lines.last().is_none_or(|&(_, l)| l != line) {
            f.lines.push((at, line));
        }
    }

    fn constant(&mut self, value: Value) -> u32 {
        let f = self.f();
        // Strings and numbers are shared within a function.
        let found = f.consts.iter().position(|c| match (c, &value) {
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a.to_bits() == b.to_bits(),
            _ => false,
        });
        match found {
            Some(i) => i as u32,
            None => {
                f.consts.push(value);
                (f.consts.len() - 1) as u32
            }
        }
    }

    fn ic(&mut self, key: PropKey) -> u32 {
        let f = self.f();
        f.ics.push(Ic::new(key));
        (f.ics.len() - 1) as u32
    }

    fn name_ic(&mut self, name: &JsStr) -> u32 {
        self.ic(PropKey::from_js(name))
    }

    // Registers.

    fn temp(&mut self) -> Compiled<Reg> {
        let f = self.f();
        let r = f.next_reg;
        if r >= NO_REG - 1 {
            return Err(String::from("SyntaxError: the function is too big"));
        }
        f.next_reg += 1;
        f.max_reg = f.max_reg.max(f.next_reg);
        Ok(r)
    }

    /// `n` registers in a row.
    fn temps(&mut self, n: usize) -> Compiled<Reg> {
        let first = self.f().next_reg;
        for _ in 0..n {
            self.temp()?;
        }
        Ok(first)
    }

    fn mark(&mut self) -> u16 {
        self.f().next_reg
    }

    fn release(&mut self, mark: u16) {
        self.f().next_reg = mark;
    }

    // Variables.

    /// Gives a scope's declarations their places (registers, or slots in
    /// its environment); returns whether it needs an environment.
    fn place_scope(&mut self, scope: ScopeId) -> Compiled<bool> {
        let mut needs_env = false;
        for &d in &self.res.scopes[scope as usize].decls.clone() {
            let decl = &self.res.decls[d as usize];
            if decl.kind == DeclKind::Import {
                continue;
            }
            if decl.captured {
                let slot = self.env_size[scope as usize];
                self.env_size[scope as usize] += 1;
                self.place[d as usize] = Place::Env { scope, slot };
                needs_env = true;
            } else if let Place::None = self.place[d as usize] {
                let r = self.temp()?;
                self.place[d as usize] = Place::Reg(r);
            }
        }
        Ok(needs_env)
    }

    fn push_env(&mut self, scope: ScopeId) {
        let size = self.env_size[scope as usize];
        self.emit(Op::PushEnv { size });
        self.envs.push(scope);
        self.f().control.push(Control::Env);
    }

    fn pop_env(&mut self) {
        self.emit(Op::PopEnv);
        self.envs.pop();
        self.f().control.pop();
    }

    /// How many environments out the scope's is.
    fn env_depth(&self, scope: ScopeId) -> Compiled<u16> {
        match self.envs.iter().rposition(|&s| s == scope) {
            Some(at) => Ok((self.envs.len() - 1 - at) as u16),
            None => Err(format!("internal error: scope {scope} has no environment")),
        }
    }

    fn load_place(&mut self, place: Place, dst: Reg) -> Compiled<()> {
        match place {
            Place::Reg(r) => {
                if r != dst {
                    self.emit(Op::Mov { dst, src: r });
                }
            }
            Place::Env { scope, slot } => {
                let depth = self.env_depth(scope)?;
                self.emit(Op::GetEnv { dst, depth, slot });
            }
            Place::None => {
                self.emit(Op::Undef { dst });
            }
        }
        Ok(())
    }

    fn store_place(&mut self, place: Place, src: Reg) -> Compiled<()> {
        match place {
            Place::Reg(r) => {
                if r != src {
                    self.emit(Op::Mov { dst: r, src });
                }
            }
            Place::Env { scope, slot } => {
                let depth = self.env_depth(scope)?;
                self.emit(Op::SetEnv { src, depth, slot });
            }
            Place::None => {}
        }
        Ok(())
    }

    /// Reads a name into `dst` (`typeof_` doesn't throw for missing
    /// globals).
    fn load_name(&mut self, id: &Ident, dst: Reg, typeof_: bool) -> Compiled<()> {
        match self.res.refs[id.id as usize] {
            Ref::Decl(d) => self.load_decl(d, dst),
            Ref::Global | Ref::None => {
                if let Some((slot, _)) = self.lex_slot(&id.name) {
                    self.emit(Op::GetLex { dst, slot });
                    return Ok(());
                }
                let ic = self.name_ic(&id.name);
                self.emit(if typeof_ { Op::TypeofGlobal { dst, ic } } else { Op::GetGlobal { dst, ic } });
                Ok(())
            }
            Ref::Dynamic(i) => {
                let (withs, fallback) = self.res.dynamic[i as usize].clone();
                let mut found_jumps = Vec::new();
                let obj = self.temp()?;
                let ic = self.name_ic(&id.name);
                let mut checks = Vec::new();
                for w in &withs {
                    self.load_place(self.place[*w as usize], obj)?;
                    let j = self.emit(Op::JumpIfHas { obj, ic, to: 0 });
                    checks.push((j, *w));
                }
                match fallback {
                    Ref::Decl(d) => self.load_decl(d, dst)?,
                    _ => {
                        self.emit(if typeof_ { Op::TypeofGlobal { dst, ic } } else { Op::GetGlobal { dst, ic } });
                    }
                }
                found_jumps.push(self.jump());
                for (j, w) in checks {
                    self.patch(j);
                    self.load_place(self.place[w as usize], obj)?;
                    self.emit(Op::GetProp { dst, obj, ic });
                    found_jumps.push(self.jump());
                }
                for j in found_jumps {
                    self.patch(j);
                }
                self.release(obj);
                Ok(())
            }
        }
    }

    fn load_decl(&mut self, d: u32, dst: Reg) -> Compiled<()> {
        if let Some(&(_, idx, ns)) = self.imports.iter().find(|(decl, ..)| *decl == d) {
            self.emit(if ns { Op::GetNamespace { dst, idx } } else { Op::GetImport { dst, idx } });
            return Ok(());
        }
        self.load_place(self.place[d as usize], dst)
    }

    /// The register a name's value is in: its own register if it has
    /// one, else `scratch` after loading it there.
    fn name_reg(&mut self, id: &Ident, scratch: Reg) -> Compiled<Reg> {
        if let Ref::Decl(d) = self.res.refs[id.id as usize]
            && let Place::Reg(r) = self.place[d as usize]
            && !self.imports.iter().any(|(decl, ..)| *decl == d)
        {
            return Ok(r);
        }
        self.load_name(id, scratch, false)?;
        Ok(scratch)
    }

    /// Assigns to a name. `init` is a declaration's own initialization
    /// (consts may be set, top-level lets are declared).
    fn store_name(&mut self, id: &Ident, src: Reg, init: Option<VarKind>) -> Compiled<()> {
        match self.res.refs[id.id as usize] {
            Ref::Decl(d) => {
                let decl = &self.res.decls[d as usize];
                if init.is_none() && decl.is_const() {
                    let msg = self.constant(Value::str("Assignment to constant variable."));
                    self.emit(Op::ThrowError { kind: 0, msg });
                    return Ok(());
                }
                if init.is_none() && decl.kind == DeclKind::SelfName {
                    // Assigning to a function expression's own name does
                    // nothing (throws in strict code).
                    if self.f().flags & STRICT != 0 {
                        let msg = self.constant(Value::str("Assignment to constant variable."));
                        self.emit(Op::ThrowError { kind: 0, msg });
                    }
                    return Ok(());
                }
                self.store_place(self.place[d as usize], src)
            }
            Ref::Global | Ref::None => {
                if let Some((slot, constant)) = self.lex_slot(&id.name) {
                    if constant && !matches!(init, Some(VarKind::Let | VarKind::Const)) {
                        let msg = self.constant(Value::str("Assignment to constant variable."));
                        self.emit(Op::ThrowError { kind: 0, msg });
                    } else {
                        self.emit(Op::SetLex { src, slot });
                    }
                    return Ok(());
                }
                let ic = self.name_ic(&id.name);
                match init {
                    Some(VarKind::Let) => self.emit(Op::DeclareLex { src, ic, kind: 0 }),
                    Some(VarKind::Const) => self.emit(Op::DeclareLex { src, ic, kind: 1 }),
                    _ => self.emit(Op::SetGlobal { src, ic }),
                };
                Ok(())
            }
            Ref::Dynamic(i) => {
                let (withs, fallback) = self.res.dynamic[i as usize].clone();
                let obj = self.temp()?;
                let ic = self.name_ic(&id.name);
                let mut checks = Vec::new();
                for w in &withs {
                    self.load_place(self.place[*w as usize], obj)?;
                    let j = self.emit(Op::JumpIfHas { obj, ic, to: 0 });
                    checks.push((j, *w));
                }
                match fallback {
                    Ref::Decl(d) => self.store_place(self.place[d as usize], src)?,
                    _ => {
                        self.emit(Op::SetGlobal { src, ic });
                    }
                }
                let mut done = vec![self.jump()];
                for (j, w) in checks {
                    self.patch(j);
                    self.load_place(self.place[w as usize], obj)?;
                    self.emit(Op::SetProp { obj, src, ic });
                    done.push(self.jump());
                }
                for j in done {
                    self.patch(j);
                }
                self.release(obj);
                Ok(())
            }
        }
    }

    // Functions.

    fn begin_function(&mut self, scope: ScopeId, flags: u32, is_async: bool, is_generator: bool) {
        let env_base = self.envs.len();
        self.fs.push(FuncState {
            ops: Vec::new(),
            consts: Vec::new(),
            ics: Vec::new(),
            funcs: Vec::new(),
            regexes: Vec::new(),
            templates: Vec::new(),
            next_reg: 0,
            max_reg: 0,
            control: Vec::new(),
            lines: Vec::new(),
            completion: None,
            flags,
            scope,
            env_base,
            is_async,
            is_generator,
        });
    }

    fn end_function(&mut self, name: JsStr, nparams: u16, length: u16, start: u32, end: u32) -> Rc<FunctionCode> {
        let f = self.fs.pop().unwrap();
        // An arrow's `super` is its enclosing function's.
        if f.flags & (ARROW | USES_SUPER) == ARROW | USES_SUPER
            && let Some(parent) = self.fs.last_mut()
        {
            parent.flags |= USES_SUPER;
        }
        self.envs.truncate(f.env_base);
        Rc::new(FunctionCode {
            name,
            ops: f.ops,
            consts: f.consts,
            ics: f.ics,
            funcs: f.funcs,
            regexes: f.regexes,
            templates: f.templates,
            imports: RefCell::new(Vec::new()),
            nregs: f.max_reg.max(nparams),
            nparams,
            length,
            flags: f.flags,
            lines: f.lines,
            source: self.source.clone(),
            start,
            end,
            module: RefCell::new(None),
        })
    }

    /// Compiles a whole script or module.
    pub fn program(mut self, program: &Program) -> Compiled<Rc<FunctionCode>> {
        let mut flags = TOP_LEVEL;
        if program.strict {
            flags |= STRICT;
        }
        let is_async = program.has_await || program.is_module;
        if is_async {
            flags |= ASYNC;
        }
        self.begin_function(program.scope, flags, is_async, false);
        let completion = self.temp()?;
        self.f().completion = Some(completion);
        self.emit(Op::Undef { dst: completion });
        if program.is_module {
            self.bind_imports(program)?;
            // A module's variables live in the environment its function
            // is given (other modules read its exports there).
            self.place_scope(program.scope)?;
            self.envs.push(program.scope);
            let size = self.env_size[program.scope as usize];
            if let Some(info) = self.module.as_mut() {
                info.env_size = size;
            }
            self.hoist_functions(&program.body)?;
        } else {
            self.declare_script_globals(program)?;
        }
        for stmt in &program.body {
            self.statement(stmt)?;
        }
        self.emit(Op::Return { src: completion });
        let len = self.source.as_ref().map_or(0, |s| s.text.len() as u32);
        Ok(self.end_function(JsStr::new(""), 0, 0, 0, len))
    }

    /// A script's `var`s and functions are the global object's: declared
    /// before it runs.
    fn declare_script_globals(&mut self, program: &Program) -> Compiled<()> {
        let mut names: Vec<Value> = Vec::new();
        let mut vars = Vec::new();
        collect_var_names(&program.body, true, &mut vars);
        for n in vars {
            if !names.iter().any(|v| matches!(v, Value::String(s) if *s == n)) {
                names.push(Value::String(n));
            }
        }
        if !names.is_empty() {
            // The names, as a constant array.
            let list = crate::value::Obj::new(None, crate::value::Kind::Array(names));
            let f = self.f();
            f.consts.push(Value::Object(list));
            let idx = (f.consts.len() - 1) as u32;
            self.emit(Op::DeclareVars { idx });
        }
        // Functions, made first.
        for stmt in &program.body {
            if let StmtKind::Function(func) = &stmt.kind
                && let Some(name) = &func.self_name
            {
                let r = self.temp()?;
                self.function_value(func, r, None)?;
                let ic = self.name_ic(&name.name);
                self.emit(Op::SetGlobal { src: r, ic });
                self.release(r);
            }
        }
        Ok(())
    }

    /// Makes the functions declared directly in a body (they exist before
    /// the body runs).
    fn hoist_functions(&mut self, body: &[Stmt]) -> Compiled<()> {
        for stmt in body {
            let func = match &stmt.kind {
                StmtKind::Function(f) => f,
                StmtKind::Export(ExportDecl::Decl(inner)) | StmtKind::Export(ExportDecl::Default(inner, _)) => match &inner.kind {
                    StmtKind::Function(f) => f,
                    _ => continue,
                },
                _ => continue,
            };
            if let Some(name) = &func.self_name {
                let mark = self.mark();
                let r = self.temp()?;
                self.function_value(func, r, None)?;
                self.store_name(name, r, Some(VarKind::Var))?;
                self.release(mark);
            } else if let StmtKind::Export(ExportDecl::Default(_, local)) = &stmt.kind {
                let mark = self.mark();
                let r = self.temp()?;
                self.function_value(func, r, None)?;
                self.store_name(local, r, Some(VarKind::Let))?;
                self.release(mark);
            }
        }
        Ok(())
    }

    /// Makes a closure for `func` into `dst`; `name` names an anonymous
    /// one (`let f = function () {}` is called "f").
    fn function_value(&mut self, func: &Rc<Function>, dst: Reg, name: Option<JsStr>) -> Compiled<()> {
        let code = self.function_code(func, name)?;
        let f = self.f();
        f.funcs.push(code);
        let idx = (f.funcs.len() - 1) as u32;
        self.emit(Op::Closure { dst, func: idx });
        Ok(())
    }

    fn function_code(&mut self, func: &Function, name: Option<JsStr>) -> Compiled<Rc<FunctionCode>> {
        let mut flags = 0;
        if func.strict {
            flags |= STRICT;
        }
        match func.kind {
            FuncKind::Arrow => flags |= ARROW,
            FuncKind::Method => flags |= METHOD,
            FuncKind::Getter | FuncKind::Setter => flags |= METHOD | ACCESSOR,
            FuncKind::Constructor { derived } => {
                flags |= CONSTRUCTOR | CLASS_CONSTRUCTOR | METHOD;
                if derived {
                    flags |= DERIVED;
                }
            }
            FuncKind::Fields | FuncKind::StaticBlock => flags |= METHOD,
            FuncKind::Normal => {
                if !func.is_async && !func.is_generator {
                    flags |= CONSTRUCTOR;
                }
            }
        }
        if func.is_async {
            flags |= ASYNC;
        }
        if func.is_generator {
            flags |= GENERATOR;
        }
        let info = self.res.funcs[func.scope as usize];
        if info.uses_arguments || func.rest.is_some() {
            flags |= KEEPS_ARGS;
        }
        self.begin_function(func.scope, flags, func.is_async, func.is_generator);
        let nparams = func.params.len() as u16;
        // Parameters arrive in the first registers.
        self.temps(func.params.len())?;
        for (i, p) in func.params.iter().enumerate() {
            if let Target::Ident(id) = &p.target
                && let Ref::Decl(d) = self.res.refs[id.id as usize]
                && !self.res.decls[d as usize].captured
                && matches!(self.place[d as usize], Place::None)
            {
                self.place[d as usize] = Place::Reg(i as Reg);
            }
        }
        if self.place_scope(func.scope)? {
            self.push_env(func.scope);
            // The function's own environment is never left by a jump.
            self.f().control.clear();
        }
        // Captured simple parameters move to the environment.
        for (i, p) in func.params.iter().enumerate() {
            if p.default.is_none()
                && let Target::Ident(id) = &p.target
                && let Ref::Decl(d) = self.res.refs[id.id as usize]
                && let Place::Env { .. } = self.place[d as usize]
            {
                self.store_place(self.place[d as usize], i as Reg)?;
            }
        }
        // `arguments`.
        if info.uses_arguments
            && let Some(&d) = self.res.scopes[func.scope as usize].decls.iter().find(|&&d| self.res.decls[d as usize].kind == DeclKind::Arguments)
        {
            let r = self.temp()?;
            self.emit(Op::Arguments { dst: r });
            self.store_place(self.place[d as usize], r)?;
        }
        // A function expression's own name.
        if let Some(name) = &func.self_name
            && let Ref::Decl(d) = self.res.refs[name.id as usize]
            && self.res.decls[d as usize].kind == DeclKind::SelfName
            && self.res.decls[d as usize].scope == func.scope
        {
            let r = self.temp()?;
            self.emit(Op::Callee { dst: r });
            self.store_place(self.place[d as usize], r)?;
        }
        // Defaults and patterns.
        for (i, p) in func.params.iter().enumerate() {
            let r = i as Reg;
            if let Some(default) = &p.default {
                let skip = self.emit(Op::JumpIfNotUndefined { src: r, to: 0 });
                let name = target_name(&p.target);
                self.expr_named(default, r, name)?;
                self.patch(skip);
            }
            match &p.target {
                Target::Ident(id) => {
                    if p.default.is_some() {
                        self.store_name(id, r, Some(VarKind::Let))?;
                    }
                }
                t => self.assign_target(t, r, Some(VarKind::Let))?,
            }
        }
        if let Some(rest) = &func.rest {
            let r = self.temp()?;
            self.emit(Op::Rest { dst: r, from: nparams });
            self.assign_target(rest, r, Some(VarKind::Let))?;
        }
        self.hoist_functions(&func.body)?;
        if func.is_generator {
            // A generator's parameters are set up when it's called; its
            // body runs when it's first asked for a value.
            self.emit(Op::GeneratorStart);
        }
        if let Some(e) = &func.expr_body {
            let r = self.temp()?;
            self.expr_to(e, r)?;
            self.emit(Op::Return { src: r });
        } else {
            for stmt in &func.body {
                self.statement(stmt)?;
            }
            let r = self.temp()?;
            self.emit(Op::Undef { dst: r });
            self.emit(Op::Return { src: r });
        }
        let name = name.or_else(|| func.name.clone()).unwrap_or_else(JsStr::empty);
        Ok(self.end_function(name, nparams, func.length() as u16, func.start, func.end))
    }

    // Statements.

    fn statements(&mut self, body: &[Stmt]) -> Compiled<()> {
        for stmt in body {
            self.statement(stmt)?;
        }
        Ok(())
    }

    /// A block's statements in its own scope.
    fn scoped(&mut self, body: &[Stmt], scope: ScopeId) -> Compiled<()> {
        let mark = self.mark();
        let env = self.place_scope(scope)?;
        if env {
            self.push_env(scope);
        }
        self.hoist_block_functions(body)?;
        self.statements(body)?;
        if env {
            self.pop_env();
        }
        self.release(mark);
        Ok(())
    }

    /// A block's function declarations are made when it's entered.
    fn hoist_block_functions(&mut self, body: &[Stmt]) -> Compiled<()> {
        for stmt in body {
            if let StmtKind::Function(func) = &stmt.kind
                && let Some(name) = &func.self_name
            {
                let mark = self.mark();
                let r = self.temp()?;
                self.function_value(func, r, None)?;
                self.store_name(name, r, Some(VarKind::Let))?;
                self.release(mark);
            }
        }
        Ok(())
    }

    fn statement(&mut self, stmt: &Stmt) -> Compiled<()> {
        self.line(stmt.line);
        let mark = self.mark();
        let result = self.statement_inner(stmt);
        self.release(mark);
        result
    }

    fn statement_inner(&mut self, stmt: &Stmt) -> Compiled<()> {
        match &stmt.kind {
            StmtKind::Expr(e) => {
                if let Some(c) = self.f().completion {
                    self.expr_to(e, c)?;
                } else {
                    self.expr_discard(e)?;
                }
            }
            StmtKind::Var(kind, list) => {
                for (target, init) in list {
                    match init {
                        Some(init) => {
                            let r = self.temp()?;
                            self.expr_named(init, r, target_name(target))?;
                            self.assign_target(target, r, Some(*kind))?;
                            self.release(r);
                        }
                        None if *kind != VarKind::Var => {
                            // `let x;` is undefined (again, each time it runs).
                            let r = self.temp()?;
                            self.emit(Op::Undef { dst: r });
                            self.assign_target(target, r, Some(*kind))?;
                            self.release(r);
                        }
                        None => {}
                    }
                }
            }
            StmtKind::Function(func) => {
                // Made when the scope began; sloppy code's block functions
                // are also the function's variable from here on.
                if let Some(name) = &func.self_name
                    && let Some(&(_, var)) = self.res.annex_b.iter().find(|(id, _)| *id == name.id)
                {
                    let r = self.temp()?;
                    self.load_name(name, r, false)?;
                    if var == u32::MAX {
                        let ic = self.name_ic(&name.name);
                        self.emit(Op::SetGlobal { src: r, ic });
                    } else {
                        self.store_place(self.place[var as usize], r)?;
                    }
                }
            }
            StmtKind::Class(class) => {
                let r = self.temp()?;
                self.class(class, r, None)?;
                if let Some(name) = &class.name {
                    self.store_name(name, r, Some(VarKind::Let))?;
                }
            }
            StmtKind::Return(value) => {
                let r = self.temp()?;
                match value {
                    Some(e) => self.expr_to(e, r)?,
                    None => {
                        self.emit(Op::Undef { dst: r });
                    }
                }
                if self.f().is_async && self.f().is_generator {
                    // An async generator's return value is awaited.
                    self.emit(Op::Await { dst: r, src: r });
                }
                self.exit(Exit::Return, Some(r))?;
            }
            StmtKind::If(test, then, otherwise) => {
                let skip = self.condition(test, false)?;
                self.statement(then)?;
                match otherwise {
                    Some(otherwise) => {
                        let end = self.jump();
                        self.patch_all(skip);
                        self.statement(otherwise)?;
                        self.patch(end);
                    }
                    None => self.patch_all(skip),
                }
            }
            StmtKind::Block(block) => self.scoped(&block.body, block.scope)?,
            StmtKind::While(..) | StmtKind::DoWhile(..) | StmtKind::For { .. } | StmtKind::ForIn { .. } | StmtKind::ForOf { .. } => self.loop_statement(stmt, Vec::new())?,
            StmtKind::Break(label) => {
                let target = self.find_target(label.as_ref(), false)?;
                self.exit(Exit::Break(target), None)?;
            }
            StmtKind::Continue(label) => {
                let target = self.find_target(label.as_ref(), true)?;
                self.exit(Exit::Continue(target), None)?;
            }
            StmtKind::Throw(e) => {
                let r = self.temp()?;
                self.expr_to(e, r)?;
                self.emit(Op::Throw { src: r });
            }
            StmtKind::Try(block, catch, finally) => self.try_statement(block, catch.as_ref(), finally.as_ref())?,
            StmtKind::Switch(value, scope, cases) => self.switch(value, *scope, cases)?,
            StmtKind::Labeled(label, body) => {
                // Labels on a loop are the loop's.
                let mut labels = vec![label.clone()];
                let mut inner = &**body;
                while let StmtKind::Labeled(l, b) = &inner.kind {
                    labels.push(l.clone());
                    inner = b;
                }
                if matches!(inner.kind, StmtKind::While(..) | StmtKind::DoWhile(..) | StmtKind::For { .. } | StmtKind::ForIn { .. } | StmtKind::ForOf { .. }) {
                    self.line(inner.line);
                    self.loop_statement(inner, labels)?;
                } else {
                    for l in &labels {
                        self.f().control.push(Control::Label { label: l.clone(), breaks: Vec::new() });
                    }
                    self.statement(inner)?;
                    for _ in &labels {
                        if let Some(Control::Label { breaks, .. }) = self.f().control.pop() {
                            self.patch_all(breaks);
                        }
                    }
                }
            }
            StmtKind::With(object, body, scope) => {
                let r = self.temp()?;
                self.expr_to(object, r)?;
                // The object, as a variable of the with's scope.
                let env = self.place_scope(*scope)?;
                if env {
                    self.push_env(*scope);
                }
                if let Some(&d) = self.res.scopes[*scope as usize].decls.first() {
                    let obj = self.temp()?;
                    self.emit(Op::Mov { dst: obj, src: r });
                    // `with (null)` throws; anything else becomes an object.
                    let msg = self.constant(Value::str("Cannot convert undefined or null to object"));
                    let ok = self.emit(Op::JumpIfNotNullish { src: obj, to: 0 });
                    self.emit(Op::ThrowError { kind: 0, msg });
                    self.patch(ok);
                    self.store_place(self.place[d as usize], obj)?;
                }
                self.statement(body)?;
                if env {
                    self.pop_env();
                }
            }
            StmtKind::Debugger => {
                self.emit(Op::Debugger);
            }
            StmtKind::Empty => {}
            StmtKind::Import(_) => {}
            StmtKind::Export(decl) => self.export(decl)?,
        }
        Ok(())
    }

    fn patch_all(&mut self, jumps: Vec<usize>) {
        for j in jumps {
            self.patch(j);
        }
    }

    /// Jumps to the end unless `test` is truthy (`jump_if`: jumps if it
    /// is). Returns the jumps to patch.
    fn condition(&mut self, test: &Expr, jump_if: bool) -> Compiled<Vec<usize>> {
        match test {
            Expr::Unary(UnOp::Not, inner) => return self.condition(inner, !jump_if),
            Expr::Logical(LogicOp::And, a, b) if !jump_if => {
                let mut jumps = self.condition(a, false)?;
                jumps.extend(self.condition(b, false)?);
                return Ok(jumps);
            }
            Expr::Logical(LogicOp::Or, a, b) if jump_if => {
                let mut jumps = self.condition(a, true)?;
                jumps.extend(self.condition(b, true)?);
                return Ok(jumps);
            }
            Expr::Logical(LogicOp::Or, a, b) if !jump_if => {
                // (a || b) false: a false and b false.
                let to_body = self.condition(a, true)?;
                let jumps = self.condition(b, false)?;
                self.patch_all(to_body);
                return Ok(jumps);
            }
            Expr::Logical(LogicOp::And, a, b) if jump_if => {
                let skip = self.condition(a, false)?;
                let jumps = self.condition(b, true)?;
                self.patch_all(skip);
                return Ok(jumps);
            }
            Expr::Binary(op @ (BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge), a, b) => {
                let cmp = match op {
                    BinOp::Lt => Cmp::Lt,
                    BinOp::Le => Cmp::Le,
                    BinOp::Gt => Cmp::Gt,
                    _ => Cmp::Ge,
                };
                let mark = self.mark();
                if let Expr::Num(n) = &**b
                    && crate::number::fract(*n) == 0.0
                    && n.abs() < 1.0e9
                {
                    let ra = self.expr_any(a)?;
                    let value = *n as i32;
                    let j = self.emit(if jump_if { Op::JumpIfCompareInt { a: ra, value, cmp, to: 0 } } else { Op::JumpIfNotCompareInt { a: ra, value, cmp, to: 0 } });
                    self.release(mark);
                    return Ok(vec![j]);
                }
                let (ra, rb) = self.operands(a, b)?;
                let j = self.emit(if jump_if { Op::JumpIfCompare { a: ra, b: rb, cmp, to: 0 } } else { Op::JumpIfNotCompare { a: ra, b: rb, cmp, to: 0 } });
                self.release(mark);
                return Ok(vec![j]);
            }
            _ => {}
        }
        let mark = self.mark();
        let r = self.expr_any(test)?;
        let j = if jump_if { self.emit(Op::JumpIf { cond: r, to: 0 }) } else { self.emit(Op::JumpIfNot { cond: r, to: 0 }) };
        self.release(mark);
        Ok(vec![j])
    }

    fn find_target(&mut self, label: Option<&JsStr>, is_continue: bool) -> Compiled<usize> {
        let control = &self.f().control;
        for i in (0..control.len()).rev() {
            match &control[i] {
                Control::Loop { labels, .. } => {
                    if label.is_none_or(|l| labels.contains(l)) {
                        return Ok(i);
                    }
                }
                Control::Label { label: l, .. } if !is_continue => {
                    if label == Some(l) {
                        return Ok(i);
                    }
                }
                Control::Switch { .. } if !is_continue && label.is_none() => return Ok(i),
                _ => {}
            }
        }
        Err(match label {
            Some(l) => format!("SyntaxError: Undefined label '{l}'"),
            None if is_continue => String::from("SyntaxError: Illegal continue statement: no surrounding iteration statement"),
            None => String::from("SyntaxError: Illegal break statement"),
        })
    }

    /// Leaves the statements down to `exit`'s target: through finally
    /// blocks, closing iterators and popping environments on the way.
    /// `value` is a return's value.
    fn exit(&mut self, exit: Exit, value: Option<Reg>) -> Compiled<()> {
        let top = self.f().control.len();
        self.exit_from(top, exit, value)
    }

    fn exit_from(&mut self, from: usize, exit: Exit, value: Option<Reg>) -> Compiled<()> {
        let stop = match exit {
            Exit::Break(t) | Exit::Continue(t) => t + 1,
            Exit::Return => 0,
        };
        let mut i = from;
        while i > stop {
            i -= 1;
            match &self.f().control[i] {
                Control::Env => {
                    self.emit(Op::PopEnv);
                }
                Control::Try => {
                    self.emit(Op::TryEnd);
                }
                Control::Loop { iter: Some(iter), .. } => {
                    let iter = *iter;
                    self.emit(Op::TryEnd);
                    self.emit(Op::IterClose { iter });
                }
                Control::Finally { kind, value: finally_value, .. } => {
                    let (kind, finally_value) = (*kind, *finally_value);
                    self.emit(Op::TryEnd);
                    let code = match exit {
                        Exit::Return => {
                            if let Some(v) = value {
                                self.emit(Op::Mov { dst: finally_value, src: v });
                            }
                            FINALLY_RETURN
                        }
                        _ => {
                            let Control::Finally { pending, .. } = &mut self.f().control[i] else { unreachable!() };
                            let code = 3 + pending.len() as i32;
                            pending.push((code, exit));
                            code
                        }
                    };
                    self.emit(Op::Int { dst: kind, value: code });
                    let j = self.jump();
                    if let Control::Finally { starts, .. } = &mut self.f().control[i] {
                        starts.push(j);
                    }
                    // The rest of the way out is taken after the finally
                    // block runs.
                    return Ok(());
                }
                _ => {}
            }
        }
        match exit {
            Exit::Return => {
                let v = value.unwrap();
                self.emit(Op::Return { src: v });
            }
            Exit::Break(t) => {
                // A `break` out of a for-of loop closes its iterator.
                if let Control::Loop { iter: Some(iter), .. } = &self.f().control[t] {
                    let iter = *iter;
                    self.emit(Op::TryEnd);
                    self.emit(Op::IterClose { iter });
                }
                let j = self.jump();
                match &mut self.f().control[t] {
                    Control::Loop { breaks, .. } | Control::Label { breaks, .. } | Control::Switch { breaks } => breaks.push(j),
                    _ => {}
                }
            }
            Exit::Continue(t) => {
                let j = self.jump();
                if let Control::Loop { continues, .. } = &mut self.f().control[t] {
                    continues.push(j);
                }
            }
        }
        Ok(())
    }

    fn try_statement(&mut self, block: &Block, catch: Option<&Catch>, finally: Option<&Block>) -> Compiled<()> {
        let mark = self.mark();
        let finally_regs = if finally.is_some() {
            let kind = self.temp()?;
            let value = self.temp()?;
            let start = self.emit(Op::TryStart { handler: 0, exc: value, finally: true });
            self.f().control.push(Control::Finally { kind, value, starts: Vec::new(), pending: Vec::new() });
            Some((kind, value, start))
        } else {
            None
        };
        if let Some(catch) = catch {
            let exc = self.temp()?;
            let start = self.emit(Op::TryStart { handler: 0, exc, finally: false });
            self.f().control.push(Control::Try);
            self.scoped(&block.body, block.scope)?;
            self.f().control.pop();
            self.emit(Op::TryEnd);
            let skip = self.jump();
            self.patch(start);
            // The catch block, with its parameter.
            let env = self.place_scope(catch.scope)?;
            if env {
                self.push_env(catch.scope);
            }
            if let Some(param) = &catch.param {
                self.assign_target(param, exc, Some(VarKind::Let))?;
            }
            self.scoped(&catch.body.body, catch.body.scope)?;
            if env {
                self.pop_env();
            }
            self.patch(skip);
        } else {
            self.scoped(&block.body, block.scope)?;
        }
        if let Some((kind, value, start)) = finally_regs {
            let Some(Control::Finally { starts, pending, .. }) = self.f().control.pop() else { unreachable!() };
            self.emit(Op::TryEnd);
            self.emit(Op::Int { dst: kind, value: FINALLY_NORMAL });
            let to_finally = self.jump();
            // Thrown: the handler lands here with the value.
            self.patch(start);
            self.emit(Op::Int { dst: kind, value: FINALLY_THROW });
            self.patch(to_finally);
            for j in starts {
                self.patch(j);
            }
            let finally = finally.unwrap();
            // The finally block may itself use registers; kind and value
            // stay put above.
            self.scoped(&finally.body, finally.scope)?;
            // Then carry on as the try block ended.
            let normal = self.emit(Op::JumpIfInt { src: kind, value: FINALLY_NORMAL, to: 0 });
            let rethrow = self.emit(Op::JumpIfInt { src: kind, value: FINALLY_THROW, to: 0 });
            let ret = self.emit(Op::JumpIfInt { src: kind, value: FINALLY_RETURN, to: 0 });
            let mut ends = Vec::new();
            for (code, exit) in pending {
                let j = self.emit(Op::JumpIfInt { src: kind, value: code, to: 0 });
                ends.push((j, exit));
            }
            let fallthrough = self.jump();
            for (j, exit) in ends {
                self.patch(j);
                self.exit(exit, None)?;
            }
            self.patch(rethrow);
            self.emit(Op::Throw { src: value });
            self.patch(ret);
            self.exit(Exit::Return, Some(value))?;
            self.patch(normal);
            self.patch(fallthrough);
        }
        self.release(mark);
        Ok(())
    }

    fn switch(&mut self, value: &Expr, scope: ScopeId, cases: &[(Option<Expr>, Vec<Stmt>)]) -> Compiled<()> {
        let mark = self.mark();
        let v = self.temp()?;
        self.expr_to(value, v)?;
        let env = self.place_scope(scope)?;
        if env {
            self.push_env(scope);
        }
        for (_, body) in cases {
            self.hoist_block_functions(body)?;
        }
        // Tests first, then the bodies in order (falling through).
        let mut to_body = Vec::new();
        let t = self.temp()?;
        for (test, _) in cases {
            if let Some(test) = test {
                self.expr_to(test, t)?;
                self.emit(Op::StrictEq { dst: t, a: v, b: t });
                to_body.push(Some(self.emit(Op::JumpIf { cond: t, to: 0 })));
            } else {
                to_body.push(None);
            }
        }
        let to_default = self.jump();
        self.f().control.push(Control::Switch { breaks: Vec::new() });
        let mut default_found = false;
        for (i, (test, body)) in cases.iter().enumerate() {
            match to_body[i] {
                Some(j) => self.patch(j),
                None => {
                    default_found = true;
                    self.patch(to_default);
                }
            }
            let _ = test;
            self.statements(body)?;
        }
        if !default_found {
            self.patch(to_default);
        }
        if let Some(Control::Switch { breaks }) = self.f().control.pop() {
            self.patch_all(breaks);
        }
        if env {
            self.pop_env();
        }
        self.release(mark);
        Ok(())
    }

    fn loop_statement(&mut self, stmt: &Stmt, labels: Vec<JsStr>) -> Compiled<()> {
        match &stmt.kind {
            StmtKind::While(test, body) => {
                let start = self.here();
                let exit = self.condition(test, false)?;
                // A simple test is asked again at the bottom, which jumps
                // back (one jump an iteration, not two).
                let inverted = is_simple(test);
                let body_start = self.here();
                self.f().control.push(Control::Loop { labels, breaks: Vec::new(), continues: Vec::new(), iter: None });
                self.statement(body)?;
                let Some(Control::Loop { breaks, continues, .. }) = self.f().control.pop() else { unreachable!() };
                if inverted {
                    self.patch_all(continues);
                    for j in self.condition(test, true)? {
                        self.patch_to(j, body_start);
                    }
                } else {
                    for j in continues {
                        self.patch_to(j, start);
                    }
                    self.emit(Op::Jump { to: start });
                }
                self.patch_all(exit);
                self.patch_all(breaks);
            }
            StmtKind::DoWhile(body, test) => {
                let start = self.here();
                self.f().control.push(Control::Loop { labels, breaks: Vec::new(), continues: Vec::new(), iter: None });
                self.statement(body)?;
                let Some(Control::Loop { breaks, continues, .. }) = self.f().control.pop() else { unreachable!() };
                self.patch_all(continues);
                let again = self.condition(test, true)?;
                for j in again {
                    self.patch_to(j, start);
                }
                self.patch_all(breaks);
            }
            StmtKind::For { init, test, update, body, scope } => {
                let mark = self.mark();
                let env = self.place_scope(*scope)?;
                if env {
                    self.push_env(*scope);
                }
                match init {
                    Some(ForInit::Var(kind, list)) => {
                        for (target, value) in list {
                            let r = self.temp()?;
                            match value {
                                Some(v) => self.expr_named(v, r, target_name(target))?,
                                None => {
                                    if *kind == VarKind::Var {
                                        self.release(r);
                                        continue;
                                    }
                                    self.emit(Op::Undef { dst: r });
                                }
                            }
                            self.assign_target(target, r, Some(*kind))?;
                            self.release(r);
                        }
                    }
                    Some(ForInit::Expr(e)) => self.expr_discard(e)?,
                    None => {}
                }
                let start = self.here();
                let exit = match test {
                    Some(t) => self.condition(t, false)?,
                    None => Vec::new(),
                };
                // A simple test is asked again at the bottom, which jumps
                // back (one jump an iteration, not two).
                let inverted = test.as_ref().is_some_and(is_simple);
                let body_start = self.here();
                self.f().control.push(Control::Loop { labels, breaks: Vec::new(), continues: Vec::new(), iter: None });
                self.statement(body)?;
                let Some(Control::Loop { breaks, continues, .. }) = self.f().control.pop() else { unreachable!() };
                self.patch_all(continues);
                if env {
                    // Each iteration's closures keep their own `let`s.
                    self.emit(Op::CopyEnv);
                }
                if let Some(u) = update {
                    self.expr_discard(u)?;
                }
                match test {
                    Some(t) if inverted => {
                        for j in self.condition(t, true)? {
                            self.patch_to(j, body_start);
                        }
                    }
                    _ => {
                        self.emit(Op::Jump { to: start });
                    }
                }
                self.patch_all(exit);
                self.patch_all(breaks);
                if env {
                    self.pop_env();
                }
                self.release(mark);
            }
            StmtKind::ForIn { left, right, body, scope } => {
                let mark = self.mark();
                let obj = self.temp()?;
                self.expr_to(right, obj)?;
                let iter = self.temp()?;
                self.emit(Op::ForIn { dst: iter, obj });
                let start = self.here();
                let key = self.temp()?;
                let done = self.emit(Op::ForInNext { dst: key, iter, done: 0 });
                self.f().control.push(Control::Loop { labels, breaks: Vec::new(), continues: Vec::new(), iter: None });
                self.for_binding(left, key, *scope, body)?;
                let Some(Control::Loop { breaks, continues, .. }) = self.f().control.pop() else { unreachable!() };
                for j in continues {
                    self.patch_to(j, start);
                }
                self.emit(Op::Jump { to: start });
                self.patch(done);
                self.patch_all(breaks);
                self.release(mark);
            }
            StmtKind::ForOf { left, right, body, scope, is_await } => {
                let mark = self.mark();
                let src = self.temp()?;
                self.expr_to(right, src)?;
                let iter = self.temps(2)?;
                self.emit(Op::GetIter { dst: iter, src, is_async: *is_await });
                let exc = self.temp()?;
                let handler = self.emit(Op::TryStart { handler: 0, exc, finally: true });
                let start = self.here();
                let value = self.temp()?;
                let done = if *is_await {
                    self.emit(Op::IterCall { dst: value, iter });
                    self.emit(Op::Await { dst: value, src: value });
                    self.emit(Op::IterResult { dst: value, src: value, done: 0 })
                } else {
                    self.emit(Op::IterNext { dst: value, iter, done: 0 })
                };
                self.f().control.push(Control::Loop { labels, breaks: Vec::new(), continues: Vec::new(), iter: Some(iter) });
                self.for_binding(left, value, *scope, body)?;
                let Some(Control::Loop { breaks, continues, .. }) = self.f().control.pop() else { unreachable!() };
                for j in continues {
                    self.patch_to(j, start);
                }
                self.emit(Op::Jump { to: start });
                self.patch(done);
                self.emit(Op::TryEnd);
                let after = self.jump();
                // Thrown out of the body: close the iterator, throw on.
                self.patch(handler);
                self.emit(Op::IterClose { iter });
                self.emit(Op::Throw { src: exc });
                self.patch(after);
                // Breaks have closed it already.
                self.patch_all(breaks);
                self.release(mark);
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    /// Each iteration of for-in/of: binds the value, in a fresh scope,
    /// then runs the body.
    fn for_binding(&mut self, left: &ForLeft, value: Reg, scope: ScopeId, body: &Stmt) -> Compiled<()> {
        let mark = self.mark();
        let env = self.place_scope(scope)?;
        if env {
            self.push_env(scope);
        }
        match left {
            ForLeft::Declare(kind, target) => self.assign_target(target, value, Some(*kind))?,
            ForLeft::Target(target) => self.assign_target(target, value, None)?,
        }
        self.statement(body)?;
        if env {
            self.pop_env();
        }
        self.release(mark);
        Ok(())
    }

    // Classes.

    /// Makes a class into `dst`.
    fn class(&mut self, class: &Class, dst: Reg, name: Option<JsStr>) -> Compiled<()> {
        let mark = self.mark();
        let scope = class.scope;
        // Private names live in the class's environment.
        let mut privates: Vec<JsStr> = Vec::new();
        for m in &class.members {
            let key = match m {
                ClassMember::Method { key, .. } | ClassMember::Field { key, .. } => key,
                ClassMember::StaticBlock(_) => continue,
            };
            if let PropName::Private(n) = key
                && !privates.contains(n)
            {
                privates.push(n.clone());
            }
        }
        let has_computed_fields = class.members.iter().any(|m| matches!(m, ClassMember::Field { key: PropName::Computed(_), .. }));
        let mut env = self.place_scope(scope)? || has_computed_fields;
        let mut private_slots = Vec::new();
        for n in &privates {
            let slot = self.env_size[scope as usize];
            self.env_size[scope as usize] += 1;
            private_slots.push((n.clone(), scope, slot));
            env = true;
        }
        let parent = match &class.extends {
            Some(e) => {
                let p = self.temp()?;
                if env {
                    self.push_env(scope);
                }
                self.expr_to(e, p)?;
                p
            }
            None => {
                if env {
                    self.push_env(scope);
                }
                NO_REG
            }
        };
        self.classes.push(ClassScope { privates: private_slots.clone() });
        for (n, scope, slot) in &private_slots {
            let r = self.temp()?;
            let idx = self.constant(Value::String(n.clone()));
            self.emit(Op::NewPrivate { dst: r, idx });
            let depth = self.env_depth(*scope)?;
            self.emit(Op::SetEnv { src: r, depth, slot: *slot });
            self.release(r);
        }
        let class_name = class.name.as_ref().map(|n| n.name.clone()).or(name).unwrap_or_else(JsStr::empty);
        // The constructor.
        let ctor_code = match &class.constructor {
            Some(ctor) => self.function_code(ctor, Some(class_name.clone()))?,
            None => self.default_constructor(class, class_name.clone())?,
        };
        let f = self.f();
        f.funcs.push(ctor_code);
        let func = (f.funcs.len() - 1) as u32;
        let proto = self.temp()?;
        self.emit(Op::Class { dst, proto, func, parent });
        // The class's own name, inside it.
        if let Some(&d) = self.res.scopes[scope as usize].decls.iter().find(|&&d| self.res.decls[d as usize].kind == DeclKind::ClassName) {
            self.store_place(self.place[d as usize], dst)?;
        }
        // Methods and accessors, and computed field names (worked out
        // now, in order).
        let mut field_keys: Vec<Option<Reg>> = Vec::new();
        for m in &class.members {
            match m {
                ClassMember::Method { is_static, key, func, kind } => {
                    let target = if *is_static { dst } else { proto };
                    let m_mark = self.mark();
                    let f_reg = self.temp()?;
                    if let PropName::Private(n) = key {
                        self.function_value(func, f_reg, None)?;
                        self.set_home_if_needed(f_reg, target);
                        let name_reg = self.private_name(n)?;
                        let kind = match kind {
                            MethodKind::Method => 0,
                            MethodKind::Getter => 1,
                            MethodKind::Setter => 2,
                        };
                        if *is_static {
                            self.emit(Op::DefinePrivateMethod { obj: dst, name: name_reg, func: f_reg, kind });
                        } else {
                            // Instance private methods are added by the
                            // fields function: keep them on the prototype
                            // under the private name, found from there.
                            self.emit(Op::DefinePrivateMethod { obj: proto, name: name_reg, func: f_reg, kind });
                        }
                        self.release(m_mark);
                        continue;
                    }
                    let k = self.prop_key(key)?;
                    if matches!(key, PropName::Computed(_)) {
                        self.function_value(func, f_reg, None)?;
                        let prefix = match kind {
                            MethodKind::Method => 0,
                            MethodKind::Getter => 1,
                            MethodKind::Setter => 2,
                        };
                        self.emit(Op::SetFunctionName { func: f_reg, name: k, prefix });
                    } else {
                        self.function_value(func, f_reg, None)?;
                    }
                    self.set_home_if_needed(f_reg, target);
                    match kind {
                        MethodKind::Method => {
                            self.emit(Op::DefineProp { obj: target, key: k, src: f_reg, flags: crate::shape::HIDDEN });
                        }
                        MethodKind::Getter | MethodKind::Setter => {
                            self.emit(Op::DefineAccessor { obj: target, key: k, func: f_reg, setter: *kind == MethodKind::Setter, enumerable: false });
                        }
                    }
                    self.release(m_mark);
                }
                ClassMember::Field { key: PropName::Computed(e), .. } => {
                    // Kept for the fields function, in the class's scope.
                    let r = self.temp()?;
                    self.expr_to(e, r)?;
                    self.emit(Op::ToPropertyKey { dst: r, src: r });
                    field_keys.push(Some(r));
                }
                ClassMember::Field { .. } => field_keys.push(None),
                ClassMember::StaticBlock(_) => {}
            }
        }
        // Computed field keys must reach the fields functions: they're
        // closures, so keys go in hidden slots of the class environment.
        let mut key_slots: Vec<Option<u16>> = Vec::new();
        for k in &field_keys {
            match k {
                Some(r) => {
                    let slot = self.env_size[scope as usize];
                    self.env_size[scope as usize] += 1;
                    let depth = self.env_depth(scope)?;
                    self.emit(Op::SetEnv { src: *r, depth, slot });
                    key_slots.push(Some(slot));
                }
                None => key_slots.push(None),
            }
        }
        // Instance fields (and private methods): a function run on each
        // new instance.
        let has_instance = class.members.iter().any(|m| matches!(m, ClassMember::Field { is_static: false, .. } | ClassMember::Method { is_static: false, key: PropName::Private(_), .. }));
        if has_instance && let Some(init) = &class.instance_init {
            let code = self.fields_function(class, init, false, &key_slots)?;
            let f = self.f();
            f.funcs.push(code);
            let idx = (f.funcs.len() - 1) as u32;
            let r = self.temp()?;
            self.emit(Op::Closure { dst: r, func: idx });
            self.emit(Op::SetHome { func: r, home: proto });
            self.emit(Op::SetFields { class: dst, func: r });
        }
        // Static fields and blocks: run now, with `this` the class.
        let has_static = class.members.iter().any(|m| matches!(m, ClassMember::Field { is_static: true, .. } | ClassMember::StaticBlock(_)));
        if has_static && let Some(init) = &class.static_init {
            let code = self.fields_function(class, init, true, &key_slots)?;
            let f = self.f();
            f.funcs.push(code);
            let idx = (f.funcs.len() - 1) as u32;
            let r = self.temp()?;
            self.emit(Op::Closure { dst: r, func: idx });
            self.emit(Op::SetHome { func: r, home: dst });
            let out = self.temp()?;
            self.emit(Op::Call { dst: out, func: r, this: dst, args: out, argc: 0 });
        }
        self.classes.pop();
        if env {
            self.pop_env();
        }
        self.release(mark);
        Ok(())
    }

    /// The function that sets up a class's fields (instance or static).
    fn fields_function(&mut self, class: &Class, init: &Function, is_static: bool, key_slots: &[Option<u16>]) -> Compiled<Rc<FunctionCode>> {
        self.begin_function(init.scope, STRICT | METHOD, false, false);
        if self.place_scope(init.scope)? {
            self.push_env(init.scope);
            self.f().control.clear();
        }
        let this = self.temp()?;
        self.emit(Op::This { dst: this });
        // Instance private methods first.
        if !is_static {
            for m in &class.members {
                if let ClassMember::Method { is_static: false, key: PropName::Private(n), kind, .. } = m {
                    let name = self.private_name(n)?;
                    let kind = match kind {
                        MethodKind::Method => 3,
                        MethodKind::Getter => 4,
                        MethodKind::Setter => 5,
                    };
                    // Copies the method from the prototype to the
                    // instance (kind + 3: "install from home").
                    self.emit(Op::DefinePrivateMethod { obj: this, name, func: NO_REG, kind });
                }
            }
        }
        let mut field_index = 0;
        for m in &class.members {
            match m {
                ClassMember::Field { is_static: s, key, value } => {
                    let slot = key_slots.get(field_index).copied().flatten();
                    field_index += 1;
                    if *s != is_static {
                        continue;
                    }
                    let mark = self.mark();
                    let v = self.temp()?;
                    let fname = match key {
                        PropName::Name(n) => Some(n.clone()),
                        PropName::Num(n) => Some(JsStr::from_string(crate::number::to_string(*n))),
                        PropName::Private(n) => Some(JsStr::from_string(format!("#{n}"))),
                        PropName::Computed(_) => None,
                    };
                    match value {
                        Some(e) => self.expr_named(e, v, fname)?,
                        None => {
                            self.emit(Op::Undef { dst: v });
                        }
                    }
                    match key {
                        PropName::Private(n) => {
                            let name = self.private_name(n)?;
                            self.emit(Op::DefinePrivate { obj: this, name, src: v });
                        }
                        PropName::Computed(_) => {
                            let k = self.temp()?;
                            let slot = slot.unwrap_or(0);
                            let depth = self.env_depth(class.scope)?;
                            self.emit(Op::GetEnv { dst: k, depth, slot });
                            self.emit(Op::DefineProp { obj: this, key: k, src: v, flags: crate::shape::DEFAULT });
                        }
                        _ => {
                            let k = self.prop_key(key)?;
                            self.emit(Op::DefineProp { obj: this, key: k, src: v, flags: crate::shape::DEFAULT });
                        }
                    }
                    self.release(mark);
                }
                ClassMember::StaticBlock(body) if is_static => {
                    self.hoist_functions(body)?;
                    self.statements(body)?;
                }
                _ => {}
            }
        }
        let r = self.temp()?;
        self.emit(Op::Undef { dst: r });
        self.emit(Op::Return { src: r });
        Ok(self.end_function(JsStr::new(if is_static { "<static_initializer>" } else { "<instance_members_initializer>" }), 0, 0, class.start, class.end))
    }

    fn default_constructor(&mut self, class: &Class, name: JsStr) -> Compiled<Rc<FunctionCode>> {
        let derived = class.extends.is_some();
        let mut flags = STRICT | CONSTRUCTOR | CLASS_CONSTRUCTOR | METHOD;
        if derived {
            flags |= DERIVED | KEEPS_ARGS;
        }
        // Its scope: the class's (it declares nothing).
        self.begin_function(class.scope, flags, false, false);
        if derived {
            // constructor(...args) { super(...args); }
            let args = self.temp()?;
            self.emit(Op::Rest { dst: args, from: 0 });
            let out = self.temp()?;
            self.emit(Op::SuperCallSpread { dst: out, args });
        }
        let r = self.temp()?;
        self.emit(Op::Undef { dst: r });
        self.emit(Op::Return { src: r });
        Ok(self.end_function(name, 0, 0, class.start, class.end))
    }

    /// Gives the function just made its home object, if it uses `super`.
    fn set_home_if_needed(&mut self, func: Reg, home: Reg) {
        if self.f().funcs.last().is_some_and(|c| c.is(USES_SUPER)) {
            self.emit(Op::SetHome { func, home });
        }
    }

        /// The register holding private name `#n`.
    fn private_name(&mut self, n: &JsStr) -> Compiled<Reg> {
        for c in self.classes.iter().rev() {
            if let Some((_, scope, slot)) = c.privates.iter().find(|(p, ..)| p == n) {
                let (scope, slot) = (*scope, *slot);
                let r = self.temp()?;
                let depth = self.env_depth(scope)?;
                self.emit(Op::GetEnv { dst: r, depth, slot });
                return Ok(r);
            }
        }
        Err(format!("SyntaxError: Private field '#{n}' must be declared in an enclosing class"))
    }

    /// A property name into a new register (as a value: a string, number
    /// or symbol).
    fn prop_key(&mut self, key: &PropName) -> Compiled<Reg> {
        let r = self.temp()?;
        match key {
            PropName::Name(n) => {
                let idx = self.constant(Value::String(n.clone()));
                self.emit(Op::Const { dst: r, idx });
            }
            PropName::Num(n) => {
                let idx = self.constant(Value::String(JsStr::from_string(crate::number::to_string(*n))));
                self.emit(Op::Const { dst: r, idx });
            }
            PropName::Computed(e) => {
                self.expr_to(e, r)?;
                self.emit(Op::ToPropertyKey { dst: r, src: r });
            }
            PropName::Private(n) => return self.private_name(n),
        }
        Ok(r)
    }

    // Modules.

    fn bind_imports(&mut self, program: &Program) -> Compiled<()> {
        let mut count = 0;
        for stmt in &program.body {
            if let StmtKind::Import(decl) = &stmt.kind {
                let module = self.module.as_mut().map(|m| &mut **m);
                let Some(info) = module else { continue };
                if let Some(id) = &decl.default
                    && let Ref::Decl(d) = self.res.refs[id.id as usize]
                {
                    info.imports.push((decl.specifier.clone(), Some(JsStr::new("default"))));
                    self.imports.push((d, count, false));
                    count += 1;
                }
                if let Some(id) = &decl.namespace
                    && let Ref::Decl(d) = self.res.refs[id.id as usize]
                {
                    info.imports.push((decl.specifier.clone(), None));
                    self.imports.push((d, count, true));
                    count += 1;
                }
                for (name, id) in &decl.named {
                    if let Ref::Decl(d) = self.res.refs[id.id as usize] {
                        info.imports.push((decl.specifier.clone(), Some(name.clone())));
                        self.imports.push((d, count, false));
                        count += 1;
                    }
                }
                if decl.default.is_none() && decl.namespace.is_none() && decl.named.is_empty() {
                    info.requests.push(decl.specifier.clone());
                }
            }
        }
        // Imported bindings are read through the import table: they must
        // not be captured into environments. Mark them placed.
        for &(d, ..) in &self.imports {
            self.place[d as usize] = Place::None;
        }
        Ok(())
    }

    fn export(&mut self, decl: &ExportDecl) -> Compiled<()> {
        match decl {
            ExportDecl::Decl(stmt) => {
                self.statement(stmt)?;
                let mut names: Vec<JsStr> = Vec::new();
                match &stmt.kind {
                    StmtKind::Var(_, list) => {
                        for (t, _) in list {
                            let mut ids = Vec::new();
                            crate::parser::bound_names(t, &mut ids);
                            names.extend(ids.into_iter().map(|i| i.name.clone()));
                        }
                    }
                    StmtKind::Function(f) => names.extend(f.self_name.iter().map(|n| n.name.clone())),
                    StmtKind::Class(c) => names.extend(c.name.iter().map(|n| n.name.clone())),
                    _ => {}
                }
                for n in names {
                    self.export_local(n.clone(), n)?;
                }
            }
            ExportDecl::Default(stmt, local) => {
                match &stmt.kind {
                    StmtKind::Expr(e) => {
                        let r = self.temp()?;
                        self.expr_named(e, r, Some(JsStr::new("default")))?;
                        self.store_name(local, r, Some(VarKind::Let))?;
                        self.export_local(local.name.clone(), JsStr::new("default"))?;
                    }
                    StmtKind::Function(f) => {
                        let local_name = f.self_name.as_ref().map(|n| n.name.clone()).unwrap_or_else(|| local.name.clone());
                        self.export_local(local_name, JsStr::new("default"))?;
                    }
                    StmtKind::Class(c) => {
                        let r = self.temp()?;
                        self.class(c, r, Some(JsStr::new("default")))?;
                        match &c.name {
                            Some(n) => {
                                self.store_name(n, r, Some(VarKind::Let))?;
                                self.export_local(n.name.clone(), JsStr::new("default"))?;
                            }
                            None => {
                                self.store_name(local, r, Some(VarKind::Let))?;
                                self.export_local(local.name.clone(), JsStr::new("default"))?;
                            }
                        }
                    }
                    _ => {}
                }
            }
            ExportDecl::Named(names, from) => {
                for (local, exported) in names {
                    match from {
                        Some(spec) => {
                            if let Some(info) = self.module.as_mut() {
                                info.reexports.push((exported.clone(), spec.clone(), Some(local.clone())));
                            }
                        }
                        None => self.export_local(local.clone(), exported.clone())?,
                    }
                }
            }
            ExportDecl::All(spec, alias) => {
                if let Some(info) = self.module.as_mut() {
                    match alias {
                        Some(a) => info.reexports.push((a.clone(), spec.clone(), None)),
                        None => info.star_exports.push(spec.clone()),
                    }
                }
            }
        }
        Ok(())
    }

    /// Records that the module scope's `local` is exported as `exported`.
    fn export_local(&mut self, local: JsStr, exported: JsStr) -> Compiled<()> {
        let scope = self.fs[0].scope;
        let d = self.res.scopes[scope as usize].decls.iter().copied().find(|&d| self.res.decls[d as usize].name == local);
        let Some(info) = self.module.as_mut() else { return Ok(()) };
        match d {
            Some(d) => {
                if let Some(&(_, idx, ns)) = self.imports.iter().find(|(decl, ..)| *decl == d) {
                    info.exports.push((exported, crate::module::ExportPlace::Import(idx, ns)));
                    return Ok(());
                }
                match self.place[d as usize] {
                    Place::Env { slot, .. } => info.exports.push((exported, crate::module::ExportPlace::Slot(slot))),
                    _ => return Err(format!("internal error: export {local} has no slot")),
                }
            }
            None => return Err(format!("SyntaxError: Export '{local}' is not defined in module")),
        }
        Ok(())
    }

    // Patterns.

    /// Assigns `value` to a pattern; `declare` for declarations.
    fn assign_target(&mut self, target: &Target, value: Reg, declare: Option<VarKind>) -> Compiled<()> {
        match target {
            Target::Ident(id) => self.store_name(id, value, declare),
            Target::Member(e) => {
                let mark = self.mark();
                self.store_member(e, value)?;
                self.release(mark);
                Ok(())
            }
            Target::Object(props, rest) => {
                let mark = self.mark();
                let msg = self.constant(Value::str("Cannot destructure 'undefined' or 'null'."));
                let ok = self.emit(Op::JumpIfNotNullish { src: value, to: 0 });
                self.emit(Op::ThrowError { kind: 0, msg });
                self.patch(ok);
                let keys_start = self.f().next_reg;
                let mut key_regs = Vec::new();
                if rest.is_some() {
                    for _ in props {
                        key_regs.push(self.temp()?);
                    }
                }
                for (i, p) in props.iter().enumerate() {
                    let pmark = self.mark();
                    let v = self.temp()?;
                    match &p.key {
                        PropName::Name(n) if rest.is_none() => {
                            let ic = self.name_ic(n);
                            self.emit(Op::GetProp { dst: v, obj: value, ic });
                        }
                        key => {
                            let k = self.prop_key(key)?;
                            if let Some(&kr) = key_regs.get(i) {
                                self.emit(Op::Mov { dst: kr, src: k });
                            }
                            self.emit(Op::GetElem { dst: v, obj: value, key: k });
                        }
                    }
                    if let Some(default) = &p.default {
                        let skip = self.emit(Op::JumpIfNotUndefined { src: v, to: 0 });
                        self.expr_named(default, v, target_name(&p.value))?;
                        self.patch(skip);
                    }
                    self.assign_target(&p.value, v, declare)?;
                    self.release(pmark);
                }
                if let Some(rest) = rest {
                    let r = self.temp()?;
                    self.emit(Op::ObjectRest { dst: r, src: value, keys: keys_start, count: props.len() as u16 });
                    self.assign_target(rest, r, declare)?;
                }
                self.release(mark);
                Ok(())
            }
            Target::Array(items, rest) => {
                let mark = self.mark();
                let iter = self.temps(2)?;
                self.emit(Op::GetIter { dst: iter, src: value, is_async: false });
                for item in items {
                    let imark = self.mark();
                    let v = self.temp()?;
                    let got = self.emit(Op::IterNext { dst: v, iter, done: 0 });
                    let have = self.jump();
                    self.patch(got);
                    self.emit(Op::Undef { dst: v });
                    self.patch(have);
                    if let Some(elem) = item {
                        if let Some(default) = &elem.default {
                            let skip = self.emit(Op::JumpIfNotUndefined { src: v, to: 0 });
                            self.expr_named(default, v, target_name(&elem.target))?;
                            self.patch(skip);
                        }
                        self.assign_target(&elem.target, v, declare)?;
                    }
                    self.release(imark);
                }
                if let Some(rest) = rest {
                    let arr = self.temp()?;
                    let v = self.temp()?;
                    self.emit(Op::NewArray { dst: arr, start: v, count: 0 });
                    let start = self.here();
                    let done = self.emit(Op::IterNext { dst: v, iter, done: 0 });
                    self.emit(Op::ArrayPush { arr, src: v });
                    self.emit(Op::Jump { to: start });
                    self.patch(done);
                    self.assign_target(rest, arr, declare)?;
                } else {
                    self.emit(Op::IterClose { iter });
                }
                self.release(mark);
                Ok(())
            }
        }
    }

    /// `object.name = value` (and `[key]`, `#name`, super).
    fn store_member(&mut self, e: &Expr, value: Reg) -> Compiled<()> {
        let Expr::Member(object, member, _) = e else { return Err(String::from("SyntaxError: Invalid assignment target")) };
        if let Expr::Super = **object {
            let k = self.member_key(member)?;
            self.f().flags |= USES_SUPER;
            self.emit(Op::SetSuper { key: k, src: value });
            return Ok(());
        }
        let obj = self.expr_any(object)?;
        match member {
            Member::Name(n) => {
                let ic = self.name_ic(n);
                self.emit(Op::SetProp { obj, src: value, ic });
            }
            Member::Computed(k) => {
                let key = self.expr_any(k)?;
                self.emit(Op::SetElem { obj, key, src: value });
            }
            Member::Private(n) => {
                let name = self.private_name(n)?;
                self.emit(Op::SetPrivate { obj, name, src: value });
            }
        }
        Ok(())
    }

    fn member_key(&mut self, member: &Member) -> Compiled<Reg> {
        let r = self.temp()?;
        match member {
            Member::Name(n) => {
                let idx = self.constant(Value::String(n.clone()));
                self.emit(Op::Const { dst: r, idx });
            }
            Member::Computed(k) => {
                self.expr_to(k, r)?;
                self.emit(Op::ToPropertyKey { dst: r, src: r });
            }
            Member::Private(_) => return Err(String::from("SyntaxError: Unexpected private name")),
        }
        Ok(r)
    }

    // Expressions.

    /// The register of a variable that lives in one and may be assigned.
    fn local_reg(&self, id: &Ident) -> Option<Reg> {
        let Ref::Decl(d) = self.res.refs[id.id as usize] else { return None };
        let decl = &self.res.decls[d as usize];
        if decl.is_const() || decl.kind == DeclKind::SelfName || self.imports.iter().any(|(x, ..)| *x == d) {
            return None;
        }
        match self.place[d as usize] {
            Place::Reg(r) => Some(r),
            _ => None,
        }
    }

    /// Evaluates for its effects only.
    fn expr_discard(&mut self, e: &Expr) -> Compiled<()> {
        let mark = self.mark();
        // Variables in registers are changed where they are.
        match e {
            Expr::Update { inc, target, .. } => {
                if let Expr::Ident(id) = &**target
                    && let Some(r) = self.local_reg(id)
                {
                    self.emit(if *inc { Op::Inc { dst: r, src: r } } else { Op::Dec { dst: r, src: r } });
                    self.release(mark);
                    return Ok(());
                }
            }
            Expr::Assign(AssignOp::Assign, target, value) if direct_target_safe(value) => {
                if let Target::Ident(id) = &**target
                    && let Some(r) = self.local_reg(id)
                {
                    self.expr_named(value, r, Some(id.name.clone()))?;
                    self.release(mark);
                    return Ok(());
                }
            }
            Expr::Assign(AssignOp::Op(bin), target, value) if is_simple(value) => {
                if let Target::Ident(id) = &**target
                    && let Some(r) = self.local_reg(id)
                {
                    if let (BinOp::Add | BinOp::Sub, Expr::Num(n)) = (bin, &**value)
                        && crate::number::fract(*n) == 0.0
                        && n.abs() < 32000.0
                    {
                        let v = if *bin == BinOp::Add { *n as i16 } else { -(*n as i16) };
                        self.emit(Op::AddInt { dst: r, a: r, value: v });
                    } else {
                        let rv = self.expr_any(value)?;
                        self.binary(*bin, r, r, rv);
                    }
                    self.release(mark);
                    return Ok(());
                }
            }
            _ => {}
        }
        match e {
            Expr::Update { inc, target, .. } => {
                // Postfix or prefix doesn't matter if unused.
                let r = self.temp()?;
                self.update(*inc, true, target, r)?;
            }
            _ => {
                self.expr_any(e)?;
            }
        }
        self.release(mark);
        Ok(())
    }

    /// Evaluates into a register: a variable's own, if it's a plain
    /// variable read, else a new one.
    fn expr_any(&mut self, e: &Expr) -> Compiled<Reg> {
        if let Expr::Ident(id) = e
            && let Ref::Decl(d) = self.res.refs[id.id as usize]
            && let Place::Reg(r) = self.place[d as usize]
            && !self.imports.iter().any(|(decl, ..)| *decl == d)
        {
            return Ok(r);
        }
        let r = self.temp()?;
        self.expr_to(e, r)?;
        Ok(r)
    }

    /// Evaluates into `dst`, naming an anonymous function or class.
    fn expr_named(&mut self, e: &Expr, dst: Reg, name: Option<JsStr>) -> Compiled<()> {
        match (e, name) {
            (Expr::Function(f), Some(name)) if f.name.is_none() => self.function_value(f, dst, Some(name)),
            (Expr::Class(c), Some(name)) if c.name.is_none() => self.class(c, dst, Some(name)),
            (e, _) => self.expr_to(e, dst),
        }
    }

    /// Two operands, the first kept safe from what the second does.
    fn operands(&mut self, a: &Expr, b: &Expr) -> Compiled<(Reg, Reg)> {
        let ra = if is_simple(b) {
            self.expr_any(a)?
        } else {
            let r = self.temp()?;
            self.expr_to(a, r)?;
            r
        };
        let rb = self.expr_any(b)?;
        Ok((ra, rb))
    }

    fn expr_to(&mut self, e: &Expr, dst: Reg) -> Compiled<()> {
        let saved = self.mark();
        let result = self.expr_inner(e, dst);
        self.release(saved);
        result
    }

    fn expr_inner(&mut self, e: &Expr, dst: Reg) -> Compiled<()> {
        match e {
            Expr::Num(n) => {
                if crate::number::fract(*n) == 0.0 && n.abs() < 2_147_483_647.0 && !(*n == 0.0 && n.is_sign_negative()) {
                    self.emit(Op::Int { dst, value: *n as i32 });
                } else {
                    let idx = self.constant(Value::Number(*n));
                    self.emit(Op::Const { dst, idx });
                }
            }
            Expr::Str(s) => {
                let idx = self.constant(Value::String(s.clone()));
                self.emit(Op::Const { dst, idx });
            }
            Expr::BigInt(digits) => {
                let value = parse_bigint_literal(digits).ok_or_else(|| String::from("SyntaxError: Invalid BigInt"))?;
                let f = self.f();
                f.consts.push(Value::BigInt(Rc::new(value)));
                let idx = (f.consts.len() - 1) as u32;
                self.emit(Op::Const { dst, idx });
            }
            Expr::Bool(b) => {
                self.emit(Op::Bool { dst, value: *b });
            }
            Expr::Null => {
                self.emit(Op::Null { dst });
            }
            Expr::Template(t) => {
                // Pieces in a row, joined as strings.
                let count = t.cooked.len() + t.exprs.len();
                if count == 1 {
                    let idx = self.constant(Value::String(t.cooked[0].clone().unwrap_or_else(JsStr::empty)));
                    self.emit(Op::Const { dst, idx });
                    return Ok(());
                }
                let start = self.temps(count)?;
                let mut at = start;
                for (i, cooked) in t.cooked.iter().enumerate() {
                    let idx = self.constant(Value::String(cooked.clone().unwrap_or_else(JsStr::empty)));
                    self.emit(Op::Const { dst: at, idx });
                    at += 1;
                    if let Some(e) = t.exprs.get(i) {
                        self.expr_to(e, at)?;
                        at += 1;
                    }
                }
                self.emit(Op::Concat { dst, start, count: count as u16 });
            }
            Expr::Tagged(tag, t) => {
                let f = self.f();
                f.templates.push((t.cooked.clone(), t.raw.clone(), RefCell::new(None)));
                let idx = (f.templates.len() - 1) as u32;
                let (func, this) = self.callee(tag)?;
                let args = self.temps(1 + t.exprs.len())?;
                self.emit(Op::Template { dst: args, idx });
                for (i, e) in t.exprs.iter().enumerate() {
                    self.expr_to(e, args + 1 + i as Reg)?;
                }
                self.emit(Op::Call { dst, func, this, args, argc: (1 + t.exprs.len()) as u16 });
            }
            Expr::Regex(regex) => {
                let f = self.f();
                f.regexes.push(regex.clone());
                let idx = (f.regexes.len() - 1) as u32;
                self.emit(Op::Regex { dst, idx });
            }
            Expr::Ident(id) => self.load_name(id, dst, false)?,
            Expr::This => {
                self.emit(Op::This { dst });
            }
            Expr::Super => return Err(String::from("SyntaxError: 'super' keyword unexpected here")),
            Expr::NewTarget => {
                self.emit(Op::NewTarget { dst });
            }
            Expr::ImportMeta => {
                self.emit(Op::ImportMeta { dst });
            }
            Expr::Array(items) => self.array(items, dst)?,
            Expr::Object(props) => self.object(props, dst)?,
            Expr::Function(f) => self.function_value(f, dst, None)?,
            Expr::Class(c) => self.class(c, dst, None)?,
            Expr::Unary(op, operand) => self.unary(*op, operand, dst)?,
            Expr::Update { inc, prefix, target } => self.update(*inc, *prefix, target, dst)?,
            Expr::Binary(op, a, b) => {
                if let (BinOp::Add | BinOp::Sub, Expr::Num(n)) = (op, &**b)
                    && crate::number::fract(*n) == 0.0
                    && n.abs() < 32000.0
                {
                    let ra = self.expr_any(a)?;
                    let value = if *op == BinOp::Add { *n as i16 } else { -(*n as i16) };
                    self.emit(Op::AddInt { dst, a: ra, value });
                    return Ok(());
                }
                let (ra, rb) = self.operands(a, b)?;
                self.binary(*op, dst, ra, rb);
            }
            Expr::Logical(op, a, b) => {
                self.expr_to(a, dst)?;
                let skip = match op {
                    LogicOp::And => self.emit(Op::JumpIfNot { cond: dst, to: 0 }),
                    LogicOp::Or => self.emit(Op::JumpIf { cond: dst, to: 0 }),
                    LogicOp::Nullish => self.emit(Op::JumpIfNotNullish { src: dst, to: 0 }),
                };
                self.expr_to(b, dst)?;
                self.patch(skip);
            }
            Expr::Assign(op, target, value) => self.assign(*op, target, value, dst)?,
            Expr::Cond(test, a, b) => {
                let skip = self.condition(test, false)?;
                self.expr_to(a, dst)?;
                let end = self.jump();
                self.patch_all(skip);
                self.expr_to(b, dst)?;
                self.patch(end);
            }
            Expr::Call(callee, args, optional) => self.call(callee, args, *optional, dst, &mut Vec::new())?,
            Expr::New(callee, args) => {
                let func = self.temp()?;
                self.expr_to(callee, func)?;
                if args.iter().any(|a| matches!(a, Item::Spread(_))) {
                    let arr = self.temp()?;
                    self.array(args, arr)?;
                    self.emit(Op::NewSpread { dst, func, args: arr });
                } else {
                    let start = self.temps(args.len())?;
                    for (i, a) in args.iter().enumerate() {
                        if let Item::Expr(e) = a {
                            self.expr_to(e, start + i as Reg)?;
                        }
                    }
                    self.emit(Op::New { dst, func, args: start, argc: args.len() as u16 });
                }
            }
            Expr::Member(..) => self.member(e, dst, &mut Vec::new())?,
            Expr::Chain(inner) => {
                let mut shorts = Vec::new();
                match &**inner {
                    Expr::Call(callee, args, optional) => self.call(callee, args, *optional, dst, &mut shorts)?,
                    other => self.member(other, dst, &mut shorts)?,
                }
                if !shorts.is_empty() {
                    let end = self.jump();
                    for j in shorts {
                        self.patch(j);
                    }
                    self.emit(Op::Undef { dst });
                    self.patch(end);
                }
            }
            Expr::Seq(list) => {
                for (i, e) in list.iter().enumerate() {
                    if i + 1 == list.len() {
                        self.expr_to(e, dst)?;
                    } else {
                        self.expr_discard(e)?;
                    }
                }
            }
            Expr::Yield(arg, delegate) => {
                let v = self.temp()?;
                match arg {
                    Some(a) => self.expr_to(a, v)?,
                    None => {
                        self.emit(Op::Undef { dst: v });
                    }
                }
                if *delegate {
                    let is_async = self.f().is_async;
                    // Async: a third register for YieldStar's state.
                    let iter = self.temps(if is_async { 3 } else { 2 })?;
                    self.emit(Op::GetIter { dst: iter, src: v, is_async });
                    if is_async {
                        self.emit(Op::Undef { dst: iter + 2 });
                    }
                    let sent = self.temp()?;
                    self.emit(Op::Undef { dst: sent });
                    self.emit(Op::YieldStar { dst, iter, sent });
                } else {
                    if self.f().is_async {
                        self.emit(Op::Await { dst: v, src: v });
                    }
                    self.emit(Op::Yield { dst, src: v });
                }
            }
            Expr::Await(a) => {
                let r = self.expr_any(a)?;
                self.emit(Op::Await { dst, src: r });
            }
            Expr::Import(spec) => {
                let r = self.expr_any(spec)?;
                self.emit(Op::DynamicImport { dst, src: r });
            }
            Expr::PrivateIn(name, object) => {
                let obj = self.expr_any(object)?;
                let n = self.private_name(name)?;
                self.emit(Op::HasPrivate { dst, obj, name: n });
            }
            Expr::Paren(inner) => self.expr_to(inner, dst)?,
            Expr::ArrowParams(..) => return Err(String::from("SyntaxError: Unexpected token '...'")),
        }
        Ok(())
    }

    fn binary(&mut self, op: BinOp, dst: Reg, a: Reg, b: Reg) {
        let op = match op {
            BinOp::Add => Op::Add { dst, a, b },
            BinOp::Sub => Op::Sub { dst, a, b },
            BinOp::Mul => Op::Mul { dst, a, b },
            BinOp::Div => Op::Div { dst, a, b },
            BinOp::Mod => Op::Mod { dst, a, b },
            BinOp::Exp => Op::Exp { dst, a, b },
            BinOp::Shl => Op::Shl { dst, a, b },
            BinOp::Shr => Op::Shr { dst, a, b },
            BinOp::UShr => Op::UShr { dst, a, b },
            BinOp::BitAnd => Op::BitAnd { dst, a, b },
            BinOp::BitOr => Op::BitOr { dst, a, b },
            BinOp::BitXor => Op::BitXor { dst, a, b },
            BinOp::Eq => Op::Eq { dst, a, b },
            BinOp::Ne => Op::Ne { dst, a, b },
            BinOp::StrictEq => Op::StrictEq { dst, a, b },
            BinOp::StrictNe => Op::StrictNe { dst, a, b },
            BinOp::Lt => Op::Compare { dst, a, b, cmp: Cmp::Lt },
            BinOp::Le => Op::Compare { dst, a, b, cmp: Cmp::Le },
            BinOp::Gt => Op::Compare { dst, a, b, cmp: Cmp::Gt },
            BinOp::Ge => Op::Compare { dst, a, b, cmp: Cmp::Ge },
            BinOp::In => Op::In { dst, key: a, obj: b },
            BinOp::InstanceOf => Op::InstanceOf { dst, a, b },
        };
        self.emit(op);
    }

    fn unary(&mut self, op: UnOp, operand: &Expr, dst: Reg) -> Compiled<()> {
        match op {
            UnOp::Typeof => {
                if let Expr::Ident(id) = operand {
                    self.load_name(id, dst, true)?;
                    self.emit(Op::Typeof { dst, src: dst });
                } else {
                    let r = self.expr_any(operand)?;
                    self.emit(Op::Typeof { dst, src: r });
                }
            }
            UnOp::Delete => match operand {
                Expr::Member(object, member, _) => {
                    if let Expr::Super = **object {
                        let msg = self.constant(Value::str("Unsupported reference to 'super'"));
                        self.emit(Op::ThrowError { kind: 1, msg });
                        return Ok(());
                    }
                    let obj = self.expr_any(object)?;
                    match member {
                        Member::Name(n) => {
                            let ic = self.name_ic(n);
                            self.emit(Op::DeleteProp { dst, obj, ic });
                        }
                        Member::Computed(k) => {
                            let key = self.expr_any(k)?;
                            self.emit(Op::DeleteElem { dst, obj, key });
                        }
                        Member::Private(_) => return Err(String::from("SyntaxError: Private fields can not be deleted")),
                    }
                }
                Expr::Chain(inner) => {
                    // delete a?.b: true if a is nullish.
                    let mut shorts = Vec::new();
                    if let Expr::Member(object, member, optional) = &**inner {
                        let obj = self.temp()?;
                        self.member_object(object, obj, &mut shorts)?;
                        if *optional {
                            shorts.push(self.emit(Op::JumpIfNullish { src: obj, to: 0 }));
                        }
                        match member {
                            Member::Name(n) => {
                                let ic = self.name_ic(n);
                                self.emit(Op::DeleteProp { dst, obj, ic });
                            }
                            Member::Computed(k) => {
                                let key = self.expr_any(k)?;
                                self.emit(Op::DeleteElem { dst, obj, key });
                            }
                            Member::Private(_) => return Err(String::from("SyntaxError: Private fields can not be deleted")),
                        }
                    } else {
                        self.expr_discard(inner)?;
                        self.emit(Op::Bool { dst, value: true });
                    }
                    let end = self.jump();
                    for j in shorts {
                        self.patch(j);
                    }
                    self.emit(Op::Bool { dst, value: true });
                    self.patch(end);
                }
                Expr::Ident(id) => {
                    // Deleting a global (sloppy code) can work; locals
                    // can't be deleted.
                    match self.res.refs[id.id as usize] {
                        Ref::Global | Ref::None => {
                            let g = self.temp()?;
                            self.emit(Op::GlobalObject { dst: g });
                            let ic = self.name_ic(&id.name);
                            self.emit(Op::DeleteProp { dst, obj: g, ic });
                        }
                        _ => {
                            self.emit(Op::Bool { dst, value: false });
                        }
                    }
                }
                other => {
                    self.expr_discard(other)?;
                    self.emit(Op::Bool { dst, value: true });
                }
            },
            UnOp::Void => {
                self.expr_discard(operand)?;
                self.emit(Op::Undef { dst });
            }
            UnOp::Neg => {
                if let Expr::Num(n) = operand {
                    let idx = self.constant(Value::Number(-n));
                    self.emit(Op::Const { dst, idx });
                    return Ok(());
                }
                let r = self.expr_any(operand)?;
                self.emit(Op::Neg { dst, src: r });
            }
            UnOp::Plus => {
                let r = self.expr_any(operand)?;
                self.emit(Op::Plus { dst, src: r });
            }
            UnOp::Not => {
                let r = self.expr_any(operand)?;
                self.emit(Op::Not { dst, src: r });
            }
            UnOp::BitNot => {
                let r = self.expr_any(operand)?;
                self.emit(Op::BitNot { dst, src: r });
            }
        }
        Ok(())
    }

    /// `++x`, `x--` and the like.
    fn update(&mut self, inc: bool, prefix: bool, target: &Expr, dst: Reg) -> Compiled<()> {
        let step = |c: &mut Self, d: Reg, s: Reg| {
            c.emit(if inc { Op::Inc { dst: d, src: s } } else { Op::Dec { dst: d, src: s } });
        };
        match target {
            Expr::Ident(id) => {
                let scratch = self.temp()?;
                let cur = self.name_reg(id, scratch)?;
                if prefix {
                    step(self, dst, cur);
                    self.store_name(id, dst, None)?;
                } else {
                    self.emit(Op::ToNumeric { dst, src: cur });
                    let new = self.temp()?;
                    step(self, new, dst);
                    self.store_name(id, new, None)?;
                }
            }
            Expr::Member(object, member, _) => {
                let obj = self.temp()?;
                let is_super = matches!(**object, Expr::Super);
                if !is_super {
                    self.expr_to(object, obj)?;
                }
                let key = match member {
                    Member::Computed(k) => {
                        let r = self.temp()?;
                        self.expr_to(k, r)?;
                        self.emit(Op::ToPropertyKey { dst: r, src: r });
                        Some(r)
                    }
                    Member::Name(n) if is_super => {
                        let r = self.temp()?;
                        let idx = self.constant(Value::String(n.clone()));
                        self.emit(Op::Const { dst: r, idx });
                        Some(r)
                    }
                    _ => None,
                };
                let cur = self.temp()?;
                self.read_member(obj, member, key, is_super, cur)?;
                let new = self.temp()?;
                if prefix {
                    step(self, new, cur);
                    self.write_member(obj, member, key, is_super, new)?;
                    self.emit(Op::Mov { dst, src: new });
                } else {
                    self.emit(Op::ToNumeric { dst: cur, src: cur });
                    step(self, new, cur);
                    self.write_member(obj, member, key, is_super, new)?;
                    self.emit(Op::Mov { dst, src: cur });
                }
            }
            _ => return Err(String::from("SyntaxError: Invalid left-hand side expression in postfix operation")),
        }
        Ok(())
    }

    fn read_member(&mut self, obj: Reg, member: &Member, key: Option<Reg>, is_super: bool, dst: Reg) -> Compiled<()> {
        if is_super {
            self.f().flags |= USES_SUPER;
            self.emit(Op::GetSuper { dst, key: key.unwrap() });
            return Ok(());
        }
        match member {
            Member::Name(n) => {
                let ic = self.name_ic(n);
                self.emit(Op::GetProp { dst, obj, ic });
            }
            Member::Computed(_) => {
                self.emit(Op::GetElem { dst, obj, key: key.unwrap() });
            }
            Member::Private(n) => {
                let name = self.private_name(n)?;
                self.emit(Op::GetPrivate { dst, obj, name });
            }
        }
        Ok(())
    }

    fn write_member(&mut self, obj: Reg, member: &Member, key: Option<Reg>, is_super: bool, src: Reg) -> Compiled<()> {
        if is_super {
            self.f().flags |= USES_SUPER;
            self.emit(Op::SetSuper { key: key.unwrap(), src });
            return Ok(());
        }
        match member {
            Member::Name(n) => {
                let ic = self.name_ic(n);
                self.emit(Op::SetProp { obj, src, ic });
            }
            Member::Computed(_) => {
                self.emit(Op::SetElem { obj, key: key.unwrap(), src });
            }
            Member::Private(n) => {
                let name = self.private_name(n)?;
                self.emit(Op::SetPrivate { obj, name, src });
            }
        }
        Ok(())
    }

    fn assign(&mut self, op: AssignOp, target: &Target, value: &Expr, dst: Reg) -> Compiled<()> {
        match op {
            AssignOp::Assign => match target {
                Target::Ident(id) => {
                    self.expr_named(value, dst, Some(id.name.clone()))?;
                    self.store_name(id, dst, None)
                }
                Target::Member(Expr::Member(object, member, _)) => {
                    // The object (and key) first, then the value.
                    let is_super = matches!(**object, Expr::Super);
                    let obj = self.temp()?;
                    if !is_super {
                        self.expr_to(object, obj)?;
                    }
                    let key = match member {
                        Member::Computed(k) => {
                            let r = self.temp()?;
                            self.expr_to(k, r)?;
                            Some(r)
                        }
                        Member::Name(n) if is_super => {
                            let r = self.temp()?;
                            let idx = self.constant(Value::String(n.clone()));
                            self.emit(Op::Const { dst: r, idx });
                            Some(r)
                        }
                        _ => None,
                    };
                    self.expr_to(value, dst)?;
                    self.write_member(obj, member, key, is_super, dst)
                }
                pattern => {
                    self.expr_to(value, dst)?;
                    self.assign_target(pattern, dst, None)
                }
            },
            AssignOp::Op(bin) => match target {
                Target::Ident(id) => {
                    let scratch = self.temp()?;
                    let cur = self.name_reg(id, scratch)?;
                    let cur = if is_simple(value) || cur == scratch {
                        cur
                    } else {
                        self.emit(Op::Mov { dst: scratch, src: cur });
                        scratch
                    };
                    let rv = self.expr_any(value)?;
                    self.binary(bin, dst, cur, rv);
                    self.store_name(id, dst, None)
                }
                Target::Member(Expr::Member(object, member, _)) => {
                    let is_super = matches!(**object, Expr::Super);
                    let obj = self.temp()?;
                    if !is_super {
                        self.expr_to(object, obj)?;
                    }
                    let key = match member {
                        Member::Computed(k) => {
                            let r = self.temp()?;
                            self.expr_to(k, r)?;
                            self.emit(Op::ToPropertyKey { dst: r, src: r });
                            Some(r)
                        }
                        Member::Name(n) if is_super => {
                            let r = self.temp()?;
                            let idx = self.constant(Value::String(n.clone()));
                            self.emit(Op::Const { dst: r, idx });
                            Some(r)
                        }
                        _ => None,
                    };
                    let cur = self.temp()?;
                    self.read_member(obj, member, key, is_super, cur)?;
                    let rv = self.expr_any(value)?;
                    self.binary(bin, dst, cur, rv);
                    self.write_member(obj, member, key, is_super, dst)
                }
                _ => Err(String::from("SyntaxError: Invalid left-hand side in assignment")),
            },
            AssignOp::Logic(logic) => {
                // a ??= b: assigns only if needed.
                let jump_over = |c: &mut Self, r: Reg| match logic {
                    LogicOp::And => c.emit(Op::JumpIfNot { cond: r, to: 0 }),
                    LogicOp::Or => c.emit(Op::JumpIf { cond: r, to: 0 }),
                    LogicOp::Nullish => c.emit(Op::JumpIfNotNullish { src: r, to: 0 }),
                };
                match target {
                    Target::Ident(id) => {
                        self.load_name(id, dst, false)?;
                        let skip = jump_over(self, dst);
                        self.expr_named(value, dst, Some(id.name.clone()))?;
                        self.store_name(id, dst, None)?;
                        self.patch(skip);
                        Ok(())
                    }
                    Target::Member(Expr::Member(object, member, _)) => {
                        let is_super = matches!(**object, Expr::Super);
                        let obj = self.temp()?;
                        if !is_super {
                            self.expr_to(object, obj)?;
                        }
                        let key = match member {
                            Member::Computed(k) => {
                                let r = self.temp()?;
                                self.expr_to(k, r)?;
                                self.emit(Op::ToPropertyKey { dst: r, src: r });
                                Some(r)
                            }
                            Member::Name(n) if is_super => {
                                let r = self.temp()?;
                                let idx = self.constant(Value::String(n.clone()));
                                self.emit(Op::Const { dst: r, idx });
                                Some(r)
                            }
                            _ => None,
                        };
                        self.read_member(obj, member, key, is_super, dst)?;
                        let skip = jump_over(self, dst);
                        self.expr_to(value, dst)?;
                        self.write_member(obj, member, key, is_super, dst)?;
                        self.patch(skip);
                        Ok(())
                    }
                    _ => Err(String::from("SyntaxError: Invalid left-hand side in assignment")),
                }
            }
        }
    }

    /// The object of a member access, into `obj` (following optional
    /// chains).
    fn member_object(&mut self, object: &Expr, obj: Reg, shorts: &mut Vec<usize>) -> Compiled<()> {
        match object {
            Expr::Member(..) => self.member(object, obj, shorts),
            Expr::Call(callee, args, optional) => self.call(callee, args, *optional, obj, shorts),
            other => self.expr_to(other, obj),
        }
    }

    /// `object.name` (or `[key]`, `#name`, `super.name`), short-circuiting
    /// optional chains through `shorts`.
    fn member(&mut self, e: &Expr, dst: Reg, shorts: &mut Vec<usize>) -> Compiled<()> {
        let Expr::Member(object, member, optional) = e else { return self.expr_to(e, dst) };
        if let Expr::Super = **object {
            let k = self.member_key(member)?;
            self.f().flags |= USES_SUPER;
            self.emit(Op::GetSuper { dst, key: k });
            return Ok(());
        }
        let obj = match &**object {
            Expr::Ident(_) if !*optional => self.expr_any(object)?,
            _ => {
                let r = self.temp()?;
                self.member_object(object, r, shorts)?;
                r
            }
        };
        if *optional {
            shorts.push(self.emit(Op::JumpIfNullish { src: obj, to: 0 }));
        }
        match member {
            Member::Name(n) => {
                let ic = self.name_ic(n);
                self.emit(Op::GetProp { dst, obj, ic });
            }
            Member::Computed(k) => {
                let key = self.expr_any(k)?;
                self.emit(Op::GetElem { dst, obj, key });
            }
            Member::Private(n) => {
                let name = self.private_name(n)?;
                self.emit(Op::GetPrivate { dst, obj, name });
            }
        }
        Ok(())
    }

    /// A callee and its `this` (for `f(...)`, `o.m(...)`, tags).
    fn callee(&mut self, callee: &Expr) -> Compiled<(Reg, Reg)> {
        self.callee_chain(callee, &mut Vec::new())
    }

    fn callee_chain(&mut self, callee: &Expr, shorts: &mut Vec<usize>) -> Compiled<(Reg, Reg)> {
        match callee {
            Expr::Member(object, member, optional) => {
                if let Expr::Super = **object {
                    let func = self.temp()?;
                    let k = self.member_key(member)?;
                    self.f().flags |= USES_SUPER;
            self.emit(Op::GetSuper { dst: func, key: k });
                    let this = self.temp()?;
                    self.emit(Op::This { dst: this });
                    return Ok((func, this));
                }
                let this = self.temp()?;
                self.member_object(object, this, shorts)?;
                if *optional {
                    shorts.push(self.emit(Op::JumpIfNullish { src: this, to: 0 }));
                }
                let func = self.temp()?;
                match member {
                    Member::Name(n) => {
                        let ic = self.name_ic(n);
                        self.emit(Op::GetProp { dst: func, obj: this, ic });
                    }
                    Member::Computed(k) => {
                        let key = self.expr_any(k)?;
                        self.emit(Op::GetElem { dst: func, obj: this, key });
                    }
                    Member::Private(n) => {
                        let name = self.private_name(n)?;
                        self.emit(Op::GetPrivate { dst: func, obj: this, name });
                    }
                }
                Ok((func, this))
            }
            Expr::Paren(inner) => self.callee_chain(inner, shorts),
            other => {
                let func = match other {
                    Expr::Ident(_) => {
                        let r = self.temp()?;
                        self.expr_to(other, r)?;
                        r
                    }
                    Expr::Call(c, a, o) => {
                        let r = self.temp()?;
                        self.call(c, a, *o, r, shorts)?;
                        r
                    }
                    _ => {
                        let r = self.temp()?;
                        self.expr_to(other, r)?;
                        r
                    }
                };
                Ok((func, NO_REG))
            }
        }
    }

    fn call(&mut self, callee: &Expr, args: &[Item], optional: bool, dst: Reg, shorts: &mut Vec<usize>) -> Compiled<()> {
        if let Expr::Super = callee {
            if args.iter().any(|a| matches!(a, Item::Spread(_))) {
                let arr = self.temp()?;
                self.array(args, arr)?;
                self.emit(Op::SuperCallSpread { dst, args: arr });
            } else {
                let start = self.temps(args.len())?;
                for (i, a) in args.iter().enumerate() {
                    if let Item::Expr(e) = a {
                        self.expr_to(e, start + i as Reg)?;
                    }
                }
                self.emit(Op::SuperCall { dst, args: start, argc: args.len() as u16 });
            }
            return Ok(());
        }
        let (func, this) = self.callee_chain(callee, shorts)?;
        if optional {
            shorts.push(self.emit(Op::JumpIfNullish { src: func, to: 0 }));
        }
        if args.iter().any(|a| matches!(a, Item::Spread(_))) {
            let arr = self.temp()?;
            self.array(args, arr)?;
            self.emit(Op::CallSpread { dst, func, this, args: arr });
        } else {
            let start = self.temps(args.len())?;
            for (i, a) in args.iter().enumerate() {
                if let Item::Expr(e) = a {
                    self.expr_to(e, start + i as Reg)?;
                }
            }
            self.emit(Op::Call { dst, func, this, args: start, argc: args.len() as u16 });
        }
        Ok(())
    }

    fn array(&mut self, items: &[Item], dst: Reg) -> Compiled<()> {
        let simple = items.iter().all(|i| matches!(i, Item::Expr(_)));
        if simple && items.len() < 64 {
            let start = self.temps(items.len())?;
            for (i, item) in items.iter().enumerate() {
                if let Item::Expr(e) = item {
                    self.expr_to(e, start + i as Reg)?;
                }
            }
            self.emit(Op::NewArray { dst, start, count: items.len() as u16 });
            return Ok(());
        }
        let arr = self.temp()?;
        self.emit(Op::NewArray { dst: arr, start: arr, count: 0 });
        let v = self.temp()?;
        for item in items {
            match item {
                Item::Expr(e) => {
                    self.expr_to(e, v)?;
                    self.emit(Op::ArrayPush { arr, src: v });
                }
                Item::Spread(e) => {
                    self.expr_to(e, v)?;
                    self.emit(Op::ArraySpread { arr, src: v });
                }
                Item::Hole => {
                    self.emit(Op::ArrayHole { arr });
                }
            }
        }
        self.emit(Op::Mov { dst, src: arr });
        Ok(())
    }

    fn object(&mut self, props: &[Prop], dst: Reg) -> Compiled<()> {
        let obj = self.temp()?;
        self.emit(Op::NewObject { dst: obj });
        for prop in props {
            let mark = self.mark();
            match prop {
                Prop::Value(PropName::Name(n), value) if index_free(n) => {
                    let v = self.temp()?;
                    self.expr_named(value, v, Some(n.clone()))?;
                    let ic = self.name_ic(n);
                    self.emit(Op::InitProp { obj, src: v, ic });
                }
                Prop::Value(key, value) => {
                    let k = self.prop_key(key)?;
                    let v = self.temp()?;
                    let name = match key {
                        PropName::Name(n) => Some(n.clone()),
                        PropName::Num(n) => Some(JsStr::from_string(crate::number::to_string(*n))),
                        _ => None,
                    };
                    self.expr_named(value, v, name)?;
                    if matches!(key, PropName::Computed(_)) && is_anonymous_function(value) {
                        self.emit(Op::SetFunctionName { func: v, name: k, prefix: 0 });
                    }
                    self.emit(Op::DefineProp { obj, key: k, src: v, flags: crate::shape::DEFAULT });
                }
                Prop::Shorthand(id) => {
                    let v = self.temp()?;
                    self.load_name(id, v, false)?;
                    let ic = self.name_ic(&id.name);
                    self.emit(Op::InitProp { obj, src: v, ic });
                }
                Prop::CoverInit(..) => return Err(String::from("SyntaxError: Invalid shorthand property initializer")),
                Prop::Method(key, func, kind) => {
                    let k = self.prop_key(key)?;
                    let f = self.temp()?;
                    self.function_value(func, f, None)?;
                    if matches!(key, PropName::Computed(_)) {
                        let prefix = match kind {
                            MethodKind::Method => 0,
                            MethodKind::Getter => 1,
                            MethodKind::Setter => 2,
                        };
                        self.emit(Op::SetFunctionName { func: f, name: k, prefix });
                    }
                    self.set_home_if_needed(f, obj);
                    match kind {
                        MethodKind::Method => {
                            self.emit(Op::DefineProp { obj, key: k, src: f, flags: crate::shape::DEFAULT });
                        }
                        _ => {
                            self.emit(Op::DefineAccessor { obj, key: k, func: f, setter: *kind == MethodKind::Setter, enumerable: true });
                        }
                    }
                }
                Prop::Spread(e) => {
                    let v = self.expr_any(e)?;
                    self.emit(Op::CopyProps { dst: obj, src: v });
                }
                Prop::Proto(e) => {
                    let v = self.expr_any(e)?;
                    self.emit(Op::SetProto { obj, proto: v });
                }
            }
            self.release(mark);
        }
        self.emit(Op::Mov { dst, src: obj });
        Ok(())
    }
}

/// Whether an expression may be compiled straight into the register of
/// the variable it's assigned to: it writes its result only at the end.
fn direct_target_safe(e: &Expr) -> bool {
    !matches!(e, Expr::Logical(..) | Expr::Update { .. } | Expr::Assign(..) | Expr::Cond(..) | Expr::Seq(_) | Expr::Yield(..) | Expr::Await(_) | Expr::Chain(_) | Expr::Paren(_) | Expr::Class(_))
}

/// Whether evaluating `e` can't change any variable (so an operand read
/// before it can stay in its variable's register).
fn is_simple(e: &Expr) -> bool {
    match e {
        Expr::Num(_) | Expr::Str(_) | Expr::Bool(_) | Expr::Null | Expr::Ident(_) | Expr::This | Expr::BigInt(_) | Expr::Regex(..) => true,
        Expr::Unary(op, inner) => *op != UnOp::Delete && is_simple(inner),
        Expr::Binary(_, a, b) | Expr::Logical(_, a, b) => is_simple(a) && is_simple(b),
        Expr::Member(o, m, _) => is_simple(o) && !matches!(m, Member::Computed(k) if !is_simple(k)),
        Expr::Cond(a, b, c) => is_simple(a) && is_simple(b) && is_simple(c),
        Expr::Template(t) => t.exprs.iter().all(is_simple),
        Expr::Array(items) => items.iter().all(|i| match i {
            Item::Expr(e) => is_simple(e),
            Item::Hole => true,
            Item::Spread(_) => false,
        }),
        Expr::Paren(e) => is_simple(e),
        _ => false,
    }
}

/// A key that isn't an array index (literals' `name: value` can use a
/// cache).
fn index_free(name: &JsStr) -> bool {
    crate::value::index_of(name).is_none() && name.as_str() != "__proto__"
}

fn is_anonymous_function(e: &Expr) -> bool {
    match e {
        Expr::Function(f) => f.name.is_none(),
        Expr::Class(c) => c.name.is_none(),
        _ => false,
    }
}

/// The name a target gives a function assigned to it.
fn target_name(target: &Target) -> Option<JsStr> {
    match target {
        Target::Ident(id) => Some(id.name.clone()),
        _ => None,
    }
}

/// `var` names a script declares (and, in sloppy code, functions in
/// blocks), with top-level functions.
fn collect_var_names(body: &[Stmt], top: bool, out: &mut Vec<JsStr>) {
    for stmt in body {
        match &stmt.kind {
            StmtKind::Var(VarKind::Var, list) => {
                for (t, _) in list {
                    let mut ids = Vec::new();
                    crate::parser::bound_names(t, &mut ids);
                    out.extend(ids.into_iter().map(|i| i.name.clone()));
                }
            }
            StmtKind::Function(f) => {
                if let Some(n) = &f.self_name
                    && (top || (!f.is_async && !f.is_generator))
                {
                    out.push(n.name.clone());
                }
            }
            StmtKind::If(_, a, b) => {
                collect_var_names(core::slice::from_ref(&**a), false, out);
                if let Some(b) = b {
                    collect_var_names(core::slice::from_ref(&**b), false, out);
                }
            }
            StmtKind::Block(b) => collect_var_names(&b.body, false, out),
            StmtKind::While(_, body) | StmtKind::DoWhile(body, _) | StmtKind::Labeled(_, body) | StmtKind::With(_, body, _) => collect_var_names(core::slice::from_ref(&**body), false, out),
            StmtKind::For { init, body, .. } => {
                if let Some(ForInit::Var(VarKind::Var, list)) = init {
                    for (t, _) in list {
                        let mut ids = Vec::new();
                        crate::parser::bound_names(t, &mut ids);
                        out.extend(ids.into_iter().map(|i| i.name.clone()));
                    }
                }
                collect_var_names(core::slice::from_ref(&**body), false, out);
            }
            StmtKind::ForIn { left, body, .. } | StmtKind::ForOf { left, body, .. } => {
                if let ForLeft::Declare(VarKind::Var, t) = left {
                    let mut ids = Vec::new();
                    crate::parser::bound_names(t, &mut ids);
                    out.extend(ids.into_iter().map(|i| i.name.clone()));
                }
                collect_var_names(core::slice::from_ref(&**body), false, out);
            }
            StmtKind::Try(block, catch, finally) => {
                collect_var_names(&block.body, false, out);
                if let Some(c) = catch {
                    collect_var_names(&c.body.body, false, out);
                }
                if let Some(f) = finally {
                    collect_var_names(&f.body, false, out);
                }
            }
            StmtKind::Switch(_, _, cases) => {
                for (_, body) in cases {
                    collect_var_names(body, false, out);
                }
            }
            _ => {}
        }
    }
}

/// A BigInt literal's value.
pub fn parse_bigint_literal(digits: &str) -> Option<crate::bigint::BigInt> {
    let lower = digits.get(..2).map(|p| p.to_ascii_lowercase());
    match lower.as_deref() {
        Some("0x") => crate::bigint::BigInt::parse_radix(&digits[2..], 16),
        Some("0o") => crate::bigint::BigInt::parse_radix(&digits[2..], 8),
        Some("0b") => crate::bigint::BigInt::parse_radix(&digits[2..], 2),
        _ => crate::bigint::BigInt::parse_radix(digits, 10),
    }
}

#[allow(dead_code)]
fn boxed<T>(v: T) -> Box<T> {
    Box::new(v)
}
