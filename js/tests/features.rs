//! The newer language features, checked against what V8 (Node) prints:
//! each `tests/features/*.js` must print exactly its `.out` file (made by
//! running the script in Node with TZ=UTC). Also ES modules through a
//! loader, and the cycle collector.

use std::cell::RefCell;
use std::rc::Rc;

use genesis_js::{Interp, Value};

/// Runs `f` on a thread with a Genesis program's stack (1 MiB).
fn on_small_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new().stack_size(1 << 20).spawn(f).unwrap().join().unwrap()
}

fn new_interp(lines: &Rc<RefCell<Vec<String>>>) -> Interp {
    let mut interp = Interp::new();
    let sink = lines.clone();
    interp.print = Box::new(move |line| sink.borrow_mut().push(line.to_string()));
    interp.clock = Box::new(|| 1_700_000_000_000.0);
    interp
}

fn check(name: &'static str) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/features");
    let source = std::fs::read_to_string(dir.join(format!("{name}.js"))).unwrap();
    let expected = std::fs::read_to_string(dir.join(format!("{name}.out"))).unwrap().replace("\r\n", "\n");
    let got = on_small_stack(move || {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let mut interp = new_interp(&lines);
        if let Err(e) = interp.run(&source) {
            lines.borrow_mut().push(format!("error: {e}"));
        }
        let out = lines.borrow().join("\n");
        out
    });
    assert_eq!(got.trim_end(), expected.trim_end(), "{name}.js");
}

#[test]
fn generators() {
    check("generators");
}

#[test]
fn async_functions_and_generators() {
    check("async");
}

#[test]
fn classes() {
    check("classes");
}

#[test]
fn modern_syntax_and_built_ins() {
    check("misc");
}

#[test]
fn deep_recursion_and_nesting() {
    check("stack");
}

#[test]
fn modules() {
    let got = on_small_stack(|| {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let mut interp = new_interp(&lines);
        let files: Vec<(&str, &str)> = vec![
            ("/math.js", "export const pi = 3.14; export let count = 0; export function bump() { count++; } export default function square(x) { return x * x; }"),
            ("/util.js", "export * from './math.js'; export { default as sq } from './math.js'; export const name = 'util';"),
            ("/lazy.js", "export const loaded = 'yes';"),
            ("/cycle-a.js", "import { b } from './cycle-b.js'; export const a = 'A'; export function getB() { return b; }"),
            ("/cycle-b.js", "import { a } from './cycle-a.js'; export const b = 'B'; export function getA() { return a; }"),
        ];
        interp.module_loader = Some(Box::new(move |spec: &str, _referrer: &str| {
            let path = spec.trim_start_matches('.');
            files.iter().find(|(p, _)| *p == path).map(|(p, s)| (p.to_string(), s.to_string())).ok_or_else(|| format!("no module {spec}"))
        }));
        let main = "
            import square, { pi, count, bump } from './math.js';
            import * as util from './util.js';
            import { getB } from './cycle-a.js';
            console.log(square(4), pi, count);
            bump(); bump();
            console.log(count, util.count, util.sq(3), util.name, Object.keys(util).join());
            console.log(getB(), import.meta.url);
            const lazy = await import('./lazy.js');
            console.log(lazy.loaded, typeof util.bump);
        ";
        if let Err(e) = interp.run_module("/main.js", main) {
            lines.borrow_mut().push(format!("error: {e}"));
        }
        let out = lines.borrow().join("\n");
        out
    });
    assert_eq!(got, "16 3.14 0\n2 2 9 util bump,count,name,pi,sq\nB /main.js\nyes function");
}

#[test]
fn collects_rings_of_garbage() {
    on_small_stack(|| {
        let lines = Rc::new(RefCell::new(Vec::new()));
        let mut interp = new_interp(&lines);
        // Closures that keep their own scope alive, and objects that point
        // at each other: rings reference counting can't free.
        interp
            .run("function ring(i) { const a = { i }; const b = { a }; a.b = b; a.self = () => a; return 1; } for (let i = 0; i < 20000; i++) ring(i);")
            .unwrap();
        let freed = interp.collect_garbage();
        assert!(freed >= 60_000, "freed {freed}");
        // What's still reachable stays.
        interp.run("globalThis.kept = { x: 1 }; kept.me = kept;").unwrap();
        interp.collect_garbage();
        let v = interp.run("kept.me.me.x").unwrap();
        assert!(matches!(v, Value::Number(n) if n == 1.0));
    });
}
