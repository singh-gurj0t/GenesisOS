//! Runs test262 tests (tc39/test262, downloaded separately) on the engine.
//!
//!   cargo run -p genesis-js --release --example test262 -- <test262 dir> <list file> [first]
//!
//! The list file names one test a line (relative to the test262 dir).
//! For each it prints "RUN path" then "PASS path", "FAIL path: why" or
//! "SKIP path: feature". `js/tools/test262.py` drives it (restarting
//! after a crash) and adds the results up by directory.

use std::cell::RefCell;
use std::io::Write;
use std::rc::Rc;

use genesis_js::{Interp, Value};

/// Features the engine doesn't have (tests needing them are skipped).
const UNSUPPORTED: &[&str] = &[
    "Atomics",
    "Atomics.waitAsync",
    "Atomics.pause",
    "tail-call-optimization",
    "Temporal",
    "ShadowRealm",
    "decorators",
    "explicit-resource-management",
    "source-phase-imports",
    "source-phase-imports-module-source",
    "import-defer",
    "json-modules",
    "import-attributes",
    "Float16Array",
    // Iterator proposals not yet in the standard.
    "joint-iteration",
    "iterator-chunking",
    "iterator-includes",
    "Iterator.prototype.join",
    "resizable-arraybuffer",
    "arraybuffer-transfer",
    "IsHTMLDDA",
    "cross-realm",
    "regexp-v-flag",
    "regexp-modifiers",
    "regexp-duplicate-named-groups",
    "RegExp.escape",
    "uint8array-base64",
    "Math.sumPrecise",
    "Error.isError",
    "upsert",
    "caller",
    "legacy-regexp",
    "Intl.DurationFormat",
    "Intl.Locale-info",
    "immutable-arraybuffer",
    "nonextensible-applies-to-private",
    "iterator-sequencing",
    "joint-iteration",
    "await-dictionary",
    "canonical-tz",
];

struct Meta {
    includes: Vec<String>,
    flags: Vec<String>,
    features: Vec<String>,
    negative: Option<(String, String)>,
}

fn list_field(text: &str, name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let key = format!("{name}:");
    let mut lines = text.lines();
    while let Some(line) = lines.next() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix(&key) {
            let rest = rest.trim();
            if rest.starts_with('[') {
                let inner = rest.trim_start_matches('[').trim_end_matches(']');
                out.extend(inner.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()));
            } else if rest.is_empty() {
                for l in lines.by_ref() {
                    let l = l.trim();
                    match l.strip_prefix("- ") {
                        Some(item) => out.push(item.trim().to_string()),
                        None => break,
                    }
                }
            }
            break;
        }
    }
    out
}

fn meta(source: &str) -> Meta {
    let front = match (source.find("/*---"), source.find("---*/")) {
        (Some(a), Some(b)) if b > a => &source[a + 5..b],
        _ => "",
    };
    let mut negative = None;
    if let Some(at) = front.find("negative:") {
        let rest = &front[at..];
        let phase = rest.lines().find_map(|l| l.trim().strip_prefix("phase:").map(|s| s.trim().to_string()));
        let kind = rest.lines().find_map(|l| l.trim().strip_prefix("type:").map(|s| s.trim().to_string()));
        if let (Some(p), Some(k)) = (phase, kind) {
            negative = Some((p, k));
        }
    }
    Meta { includes: list_field(front, "includes"), flags: list_field(front, "flags"), features: list_field(front, "features"), negative }
}

/// The error's constructor name, for a thrown value.
fn error_name(interp: &mut Interp, thrown: &Value) -> String {
    if let Ok(c) = interp.get(thrown, "constructor")
        && let Ok(Value::String(n)) = interp.get(&c, "name")
    {
        return n.to_string();
    }
    interp.describe(thrown)
}

fn run_test(root: &std::path::Path, rel: &str) -> Result<(), String> {
    let path = root.join(rel);
    let source = std::fs::read_to_string(&path).map_err(|e| format!("read: {e}"))?;
    let m = meta(&source);
    if let Some(f) = m.features.iter().find(|f| UNSUPPORTED.contains(&f.as_str())) {
        return Err(format!("SKIP {f}"));
    }
    let output = Rc::new(RefCell::new(Vec::<String>::new()));
    let mut interp = Interp::new();
    interp.max_steps = 20_000_000;
    let sink = output.clone();
    interp.print = Box::new(move |line| sink.borrow_mut().push(line.to_string()));
    let harness = root.join("harness");
    // $262 and print.
    let host = r#"
        var print = function () { console.log.apply(console, arguments); };
        var $262 = {
            global: globalThis,
            gc: function () {},
            evalScript: function (code) { return (0, eval)(code); },
            detachArrayBuffer: function () { throw new Test262Error('detachArrayBuffer is not supported'); },
            createRealm: function () { throw new Test262Error('createRealm is not supported'); },
            agent: {},
            IsHTMLDDA: undefined,
        };
    "#;
    let raw = m.flags.iter().any(|f| f == "raw");
    if !raw {
        let mut prelude = String::from(host);
        let mut includes = vec!["assert.js".to_string(), "sta.js".to_string()];
        if m.flags.iter().any(|f| f == "async") {
            includes.push("doneprintHandle.js".to_string());
        }
        includes.extend(m.includes.iter().cloned());
        for inc in includes {
            let text = std::fs::read_to_string(harness.join(&inc)).map_err(|e| format!("include {inc}: {e}"))?;
            prelude.push_str(&text);
            prelude.push('\n');
        }
        if let Err(e) = interp.run_script(&prelude, "harness") {
            let d = interp.describe(&e);
            return Err(format!("harness failed: {d}"));
        }
    }
    let strict = m.flags.iter().any(|f| f == "onlyStrict");
    let is_module = m.flags.iter().any(|f| f == "module");
    // Modules (and scripts' import()) load files next to the test.
    let dir = path.parent().unwrap().to_path_buf();
    interp.module_loader = Some(Box::new(move |spec: &str, referrer: &str| {
        let r = std::path::Path::new(referrer);
        let base = if r.is_absolute() { r.parent().unwrap().to_path_buf() } else { dir.clone() };
        let p = base.join(spec);
        let text = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
        Ok((p.to_string_lossy().into_owned(), text))
    }));
    let result = if is_module {
        match interp.run_module(&path.to_string_lossy(), &source) {
            Ok(_) => Ok(Value::Undefined),
            Err(e) => Err(e),
        }
    } else {
        let text = if strict { format!("'use strict';\n{source}") } else { source.clone() };
        let r = interp.run_script(&text, rel);
        match r {
            Ok(v) => {
                interp.run_event_loop();
                Ok(v)
            }
            Err(e) => {
                let name = error_name(&mut interp, &e);
                let d = interp.describe(&e);
                Err(format!("{name}|{d}"))
            }
        }
    };
    match (&m.negative, result) {
        (Some((_, kind)), Err(e)) => {
            let name = e.split('|').next().unwrap_or("");
            if name == kind || e.contains(&format!("{kind}:")) || e.starts_with(kind.as_str()) {
                Ok(())
            } else {
                Err(format!("expected {kind}, got {e}"))
            }
        }
        (Some((phase, kind)), Ok(_)) => Err(format!("expected {phase} {kind}, but it ran")),
        (None, Err(e)) => Err(e.split_once('|').map_or(e.clone(), |(_, d)| d.to_string())),
        (None, Ok(_)) => {
            if m.flags.iter().any(|f| f == "async") {
                let out = output.borrow();
                if out.iter().any(|l| l.contains("Test262:AsyncTestComplete")) {
                    return Ok(());
                }
                let why = out.iter().find(|l| l.contains("Test262:AsyncTestFailure")).cloned().unwrap_or_else(|| String::from("async test didn't finish"));
                return Err(why);
            }
            Ok(())
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let root = std::path::PathBuf::from(&args[1]);
    let list = std::fs::read_to_string(&args[2]).unwrap();
    let first: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(0);
    let tests: Vec<String> = list.lines().filter(|l| !l.trim().is_empty()).map(String::from).collect();
    // A big stack: some tests nest deeply.
    let handle = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let stdout = std::io::stdout();
            for (i, rel) in tests.iter().enumerate().skip(first) {
                {
                    let mut out = stdout.lock();
                    let _ = writeln!(out, "RUN {i} {rel}");
                    let _ = out.flush();
                }
                let result = run_test(&root, rel);
                let mut out = stdout.lock();
                match result {
                    Ok(()) => {
                        let _ = writeln!(out, "PASS {rel}");
                    }
                    Err(e) if e.starts_with("SKIP ") => {
                        let _ = writeln!(out, "SKIP {rel}: {}", &e[5..]);
                    }
                    Err(e) => {
                        let e: String = e.chars().take(300).collect::<String>().replace('\n', " ");
                        let _ = writeln!(out, "FAIL {rel}: {e}");
                    }
                }
                let _ = out.flush();
            }
        })
        .unwrap();
    let _ = handle.join();
}
