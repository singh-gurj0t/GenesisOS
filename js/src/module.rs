//! ES modules: `import` and `export`, `import * as ns`, re-exports, and
//! dynamic `import()`. The host supplies module source through
//! [`Interp::module_loader`] (given a specifier and the importing module's
//! address, it returns the resolved address and the text); each address is
//! loaded once. A module's top-level variables live in one environment,
//! which modules that import from it read (so imports are live).

use alloc::format;
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use crate::bytecode::FunctionCode;
use crate::interp::{Interp, Thrown};
use crate::shape;
use crate::string::JsStr;
use crate::value::*;

/// What compiling a module found out about it.
#[derive(Default)]
pub struct ModuleInfo {
    /// Each import: the module, and the name (None: the namespace).
    pub imports: Vec<(JsStr, Option<JsStr>)>,
    /// What it exports, and where that lives.
    pub exports: Vec<(JsStr, ExportPlace)>,
    /// `export { a as b } from 'm'`: (exported, module, imported; None for
    /// `export * as ns`).
    pub reexports: Vec<(JsStr, JsStr, Option<JsStr>)>,
    /// `export * from 'm'`.
    pub star_exports: Vec<JsStr>,
    /// `import 'm'` (just run it).
    pub requests: Vec<JsStr>,
    /// The size of its top-level environment.
    pub env_size: u16,
}

#[derive(Clone, Copy, Debug)]
pub enum ExportPlace {
    /// A slot of the module's environment.
    Slot(u16),
    /// One of its imports, passed on (namespace if true).
    Import(u32, bool),
}

/// An import, once linked.
#[derive(Clone)]
pub enum ImportCell {
    Unlinked(JsStr),
    Binding(Rc<Module>, JsStr),
    Namespace(Rc<Module>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Loaded,
    Linked,
    Evaluating,
    Evaluated,
    Failed,
}

pub struct Module {
    pub url: JsStr,
    pub code: Rc<FunctionCode>,
    pub info: ModuleInfo,
    pub env: Env,
    pub imports: RefCell<Vec<ImportCell>>,
    /// The modules its imports and re-exports name, by specifier.
    pub deps: RefCell<Vec<(JsStr, Rc<Module>)>>,
    pub namespace: RefCell<Option<Obj>>,
    pub status: Cell<Status>,
    pub error: RefCell<Option<Value>>,
}

impl Module {
    fn dep(&self, specifier: &JsStr) -> Option<Rc<Module>> {
        self.deps.borrow().iter().find(|(s, _)| s == specifier).map(|(_, m)| m.clone())
    }

    /// The value it exports as `name`.
    pub fn export_value(&self, name: &JsStr) -> Option<Value> {
        self.export_value_guarded(name, &mut Vec::new())
    }

    fn export_value_guarded(&self, name: &JsStr, seen: &mut Vec<usize>) -> Option<Value> {
        let me = self as *const Module as usize;
        if seen.contains(&me) {
            return None;
        }
        seen.push(me);
        if let Some((_, place)) = self.info.exports.iter().find(|(n, _)| n == name) {
            return match place {
                ExportPlace::Slot(s) => Some(self.env.get(*s as usize)),
                ExportPlace::Import(idx, false) => match self.imports.borrow().get(*idx as usize) {
                    Some(ImportCell::Binding(m, n)) => m.export_value_guarded(n, seen),
                    _ => None,
                },
                ExportPlace::Import(idx, true) => match self.imports.borrow().get(*idx as usize) {
                    Some(ImportCell::Namespace(m)) => m.namespace.borrow().clone().map(Value::Object),
                    _ => None,
                },
            };
        }
        for (exported, spec, imported) in &self.info.reexports {
            if exported == name {
                let m = self.dep(spec)?;
                return match imported {
                    Some(n) => m.export_value_guarded(n, seen),
                    None => m.namespace.borrow().clone().map(Value::Object),
                };
            }
        }
        if name.as_str() != "default" {
            for spec in &self.info.star_exports {
                if let Some(m) = self.dep(spec)
                    && let Some(v) = m.export_value_guarded(name, seen)
                {
                    return Some(v);
                }
            }
        }
        None
    }

    /// Whether it exports `name` at all.
    fn exports(&self, name: &JsStr, seen: &mut Vec<usize>) -> bool {
        let me = self as *const Module as usize;
        if seen.contains(&me) {
            return false;
        }
        seen.push(me);
        if self.info.exports.iter().any(|(n, _)| n == name) || self.info.reexports.iter().any(|(n, ..)| n == name) {
            return true;
        }
        name.as_str() != "default" && self.info.star_exports.iter().any(|s| self.dep(s).is_some_and(|m| m.exports(name, seen)))
    }

    /// Every name it exports.
    pub fn export_names(&self) -> Vec<JsStr> {
        let mut names = Vec::new();
        self.collect_names(&mut names, &mut Vec::new());
        names
    }

    fn collect_names(&self, names: &mut Vec<JsStr>, seen: &mut Vec<usize>) {
        let me = self as *const Module as usize;
        if seen.contains(&me) {
            return;
        }
        seen.push(me);
        for (n, _) in &self.info.exports {
            if !names.contains(n) {
                names.push(n.clone());
            }
        }
        for (n, ..) in &self.info.reexports {
            if !names.contains(n) {
                names.push(n.clone());
            }
        }
        for spec in &self.info.star_exports {
            if let Some(m) = self.dep(spec) {
                let mut inner = Vec::new();
                m.collect_names(&mut inner, seen);
                for n in inner {
                    if n.as_str() != "default" && !names.contains(&n) {
                        names.push(n);
                    }
                }
            }
        }
    }
}

/// The modules loaded so far.
#[derive(Default)]
pub struct Registry {
    pub modules: Vec<Rc<Module>>,
}

/// Points every function in `code` at its module.
fn set_module(code: &Rc<FunctionCode>, module: &Weak<Module>) {
    *code.module.borrow_mut() = Some(module.clone());
    for f in &code.funcs {
        set_module(f, module);
    }
}

fn module_of(code: &FunctionCode) -> Option<Rc<Module>> {
    code.module.borrow().as_ref().and_then(Weak::upgrade)
}

impl Interp {
    /// Runs a module given its address and text (`<script
    /// type="module">`), loading what it imports. Returns its namespace.
    pub fn run_module(&mut self, url: &str, source: &str) -> Result<Value, String> {
        self.steps = 0;
        let result = self.load_and_run(url, source);
        let result = match result {
            Ok(m) => Ok(self.namespace_of(&m)),
            Err(e) => Err(self.describe(&e)),
        };
        self.run_event_loop();
        result
    }

    fn load_and_run(&mut self, url: &str, source: &str) -> Thrown<Rc<Module>> {
        let m = match self.modules.modules.iter().find(|m| m.url.as_str() == url) {
            Some(m) => m.clone(),
            None => self.compile_module(url, source)?,
        };
        self.load_deps(&m)?;
        self.link(&m)?;
        self.evaluate(&m)?;
        Ok(m)
    }

    /// Loads (fetching through the host) the module `specifier` names,
    /// from the module at `referrer`.
    fn load(&mut self, specifier: &str, referrer: &str) -> Thrown<Rc<Module>> {
        let Some(loader) = self.module_loader.as_mut() else {
            return self.type_error(format!("Failed to resolve module specifier \"{specifier}\""));
        };
        let (url, source) = match loader(specifier, referrer) {
            Ok(found) => found,
            Err(e) => return self.type_error(format!("Failed to fetch module {specifier}: {e}")),
        };
        if let Some(m) = self.modules.modules.iter().find(|m| m.url.as_str() == url) {
            return Ok(m.clone());
        }
        self.compile_module(&url, &source)
    }

    fn compile_module(&mut self, url: &str, source: &str) -> Thrown<Rc<Module>> {
        let program = match crate::parser::parse(source, crate::parser::Goal::Module) {
            Ok(p) => p,
            Err(e) => return self.throw("SyntaxError", e),
        };
        let res = crate::resolve::resolve(&program);
        let src = Rc::new(crate::bytecode::Source { text: Rc::from(source), name: JsStr::new(url) });
        let mut info = ModuleInfo::default();
        let code = {
            let compiler = crate::compiler::Compiler::new(&res, Some(src)).with_module(&mut info);
            match compiler.program(&program) {
                Ok(code) => code,
                Err(e) => {
                    let e = e.strip_prefix("SyntaxError: ").map(String::from).unwrap_or(e);
                    return self.throw("SyntaxError", e);
                }
            }
        };
        let env = EnvData::new(info.env_size as usize, None);
        let imports = info.imports.iter().map(|(s, _)| ImportCell::Unlinked(s.clone())).collect();
        let m = Rc::new(Module {
            url: JsStr::new(url),
            code: code.clone(),
            info,
            env,
            imports: RefCell::new(imports),
            deps: RefCell::new(Vec::new()),
            namespace: RefCell::new(None),
            status: Cell::new(Status::Loaded),
            error: RefCell::new(None),
        });
        set_module(&code, &Rc::downgrade(&m));
        self.modules.modules.push(m.clone());
        Ok(m)
    }

    /// Loads everything a module names, and what those name, once each.
    fn load_deps(&mut self, m: &Rc<Module>) -> Thrown<()> {
        let mut work = alloc::vec![m.clone()];
        let mut done: Vec<usize> = Vec::new();
        while let Some(m) = work.pop() {
            let me = Rc::as_ptr(&m) as usize;
            if done.contains(&me) {
                continue;
            }
            done.push(me);
            let mut specs: Vec<JsStr> = Vec::new();
            specs.extend(m.info.imports.iter().map(|(s, _)| s.clone()));
            specs.extend(m.info.reexports.iter().map(|(_, s, _)| s.clone()));
            specs.extend(m.info.star_exports.iter().cloned());
            specs.extend(m.info.requests.iter().cloned());
            for spec in specs {
                if m.dep(&spec).is_some() {
                    continue;
                }
                let dep = self.load(&spec, &m.url)?;
                m.deps.borrow_mut().push((spec, dep.clone()));
                work.push(dep);
            }
        }
        Ok(())
    }

    /// Connects each import to what it names.
    fn link(&mut self, m: &Rc<Module>) -> Thrown<()> {
        let mut work = alloc::vec![m.clone()];
        while let Some(m) = work.pop() {
            if m.status.get() != Status::Loaded {
                continue;
            }
            m.status.set(Status::Linked);
            for (i, (spec, name)) in m.info.imports.iter().enumerate() {
                let Some(dep) = m.dep(spec) else { continue };
                let cell = match name {
                    None => {
                        self.namespace_of(&dep);
                        ImportCell::Namespace(dep.clone())
                    }
                    Some(n) => {
                        if !dep.exports(n, &mut Vec::new()) {
                            m.status.set(Status::Failed);
                            return self.throw("SyntaxError", format!("The requested module '{spec}' does not provide an export named '{n}'"));
                        }
                        ImportCell::Binding(dep.clone(), n.clone())
                    }
                };
                m.imports.borrow_mut()[i] = cell;
            }
            for (_, dep) in m.deps.borrow().iter() {
                work.push(dep.clone());
            }
        }
        Ok(())
    }

    /// Runs a module after what it depends on.
    fn evaluate(&mut self, m: &Rc<Module>) -> Thrown<()> {
        match m.status.get() {
            Status::Evaluated | Status::Evaluating => return Ok(()),
            Status::Failed => {
                let e = m.error.borrow().clone().unwrap_or(Value::Undefined);
                return Err(e);
            }
            _ => {}
        }
        m.status.set(Status::Evaluating);
        let deps: Vec<Rc<Module>> = m.deps.borrow().iter().map(|(_, d)| d.clone()).collect();
        for dep in deps {
            if let Err(e) = self.evaluate(&dep) {
                m.status.set(Status::Failed);
                *m.error.borrow_mut() = Some(e.clone());
                return Err(e);
            }
        }
        let closure = Closure::new(m.code.clone(), Some(m.env.clone()));
        let f = Obj::new(Some(self.protos.function.clone()), Kind::Function(Func::Script(closure)));
        let result = self.call(&Value::Object(f), Value::Undefined, Vec::new()).and_then(|v| match Interp::as_promise(&v) {
            Some(p) => self.await_value(Value::Object(p)),
            None => Ok(v),
        });
        match result {
            Ok(_) => {
                m.status.set(Status::Evaluated);
                Ok(())
            }
            Err(e) => {
                m.status.set(Status::Failed);
                *m.error.borrow_mut() = Some(e.clone());
                Err(e)
            }
        }
    }

    /// A module's namespace object (`import * as ns`).
    pub fn namespace_of(&mut self, m: &Rc<Module>) -> Value {
        if let Some(ns) = m.namespace.borrow().as_ref() {
            return Value::Object(ns.clone());
        }
        let ns = Obj::new(None, Kind::Namespace(m.clone()));
        ns.borrow_mut().define_own(PropKey::Sym(self.sym.to_string_tag.clone()), Value::str("Module"), 0);
        ns.borrow_mut().flags &= !EXTENSIBLE;
        *m.namespace.borrow_mut() = Some(ns.clone());
        Value::Object(ns)
    }

    /// `import(specifier)` from a module's code (or a script's): a promise
    /// of the namespace.
    pub fn import_module(&mut self, specifier: &str, referrer: &str) -> Value {
        let promise = self.new_promise();
        let result = self.load(specifier, referrer).and_then(|m| {
            self.load_deps(&m)?;
            self.link(&m)?;
            self.evaluate(&m)?;
            Ok(m)
        });
        match result {
            Ok(m) => {
                let ns = self.namespace_of(&m);
                self.resolve_promise(&promise, ns);
            }
            Err(e) => self.settle(&promise, e, true),
        }
        Value::Object(promise)
    }
}

pub fn import_meta(interp: &mut Interp, code: &FunctionCode) -> Value {
    let url = module_of(code).map(|m| m.url.clone()).unwrap_or_else(JsStr::empty);
    let o = interp.object();
    o.define_key(PropKey::Str(JsStr::new("url")), Value::String(url), shape::DEFAULT);
    Value::Object(o)
}

pub fn dynamic_import(interp: &mut Interp, code: &FunctionCode, specifier: &Value) -> Value {
    let referrer = module_of(code).map(|m| String::from(m.url.as_str())).or_else(|| code.source.as_ref().map(|s| String::from(s.name.as_str()))).unwrap_or_default();
    let spec = match interp.to_string(specifier) {
        Ok(s) => s,
        Err(e) => {
            let p = interp.new_promise();
            interp.settle(&p, e, true);
            return Value::Object(p);
        }
    };
    interp.import_module(&spec, &referrer)
}

/// An imported binding's current value (Err: its name, not yet set).
pub fn read_import(code: &FunctionCode, idx: u32) -> Result<Value, String> {
    let Some(m) = module_of(code) else { return Ok(Value::Undefined) };
    let cell = m.imports.borrow().get(idx as usize).cloned();
    match cell {
        Some(ImportCell::Binding(dep, name)) => Ok(dep.export_value(&name).unwrap_or(Value::Undefined)),
        Some(ImportCell::Unlinked(name)) => Err(String::from(name.as_str())),
        _ => Ok(Value::Undefined),
    }
}

pub fn read_namespace(interp: &mut Interp, code: &FunctionCode, idx: u32) -> Value {
    let Some(m) = module_of(code) else { return Value::Undefined };
    let cell = m.imports.borrow().get(idx as usize).cloned();
    match cell {
        Some(ImportCell::Namespace(dep)) => interp.namespace_of(&dep),
        Some(ImportCell::Binding(dep, name)) => dep.export_value(&name).unwrap_or(Value::Undefined),
        _ => Value::Undefined,
    }
}
