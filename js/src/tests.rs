//! Scripts, and what they should print.

use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::Interp;

/// Runs `source`; returns what it printed, a line each, and then its value
/// (or its error).
fn run(source: &str) -> String {
    let lines = Rc::new(RefCell::new(Vec::<String>::new()));
    let mut interp = Interp::new();
    let sink = lines.clone();
    interp.print = alloc::boxed::Box::new(move |line| sink.borrow_mut().push(String::from(line)));
    interp.clock = alloc::boxed::Box::new(|| 1_700_000_000_000.0);
    let result = match interp.run(source) {
        Ok(value) => interp.display(&value),
        Err(error) => alloc::format!("error: {error}"),
    };
    let mut out = lines.borrow().join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(&result);
    out
}

fn value(source: &str) -> String {
    run(source)
}

#[test]
fn arithmetic_and_strings() {
    assert_eq!(value("1 + 2 * 3"), "7");
    assert_eq!(value("(1 + 2) * 3"), "9");
    assert_eq!(value("2 ** 3 ** 2"), "512");
    assert_eq!(value("7 % 3 + 10 / 4"), "3.5");
    assert_eq!(value("'a' + 1 + 2"), "a12");
    assert_eq!(value("1 + 2 + 'a'"), "3a");
    assert_eq!(value("'5' * '2'"), "10");
    assert_eq!(value("0.1 + 0.2"), "0.30000000000000004");
    assert_eq!(value("1 / 0"), "Infinity");
    assert_eq!(value("typeof null + typeof undefined + typeof 1 + typeof 'x' + typeof {} + typeof (() => 1)"), "objectundefinednumberstringobjectfunction");
    assert_eq!(value("5 & 3 | 8 ^ 1"), "9");
    assert_eq!(value("-1 >>> 28"), "15");
    assert_eq!(value("`sum: ${1 + 2}, ${'x'.repeat(3)}`"), "sum: 3, xxx");
    assert_eq!(value("'abc'.length + 'héllo'.length"), "8");
}

#[test]
fn equality_and_logic() {
    assert_eq!(value("[1 == '1', 1 === '1', null == undefined, null === undefined, NaN == NaN]"), "[ true, false, true, false, false ]");
    assert_eq!(value("[0 || 'a', 0 ?? 'a', null ?? 'b', 1 && 2, '' && 3]"), "[ 'a', 0, 'b', 2, '' ]");
    assert_eq!(value("let a = null; a ??= 5; let b = 1; b ||= 9; let c = 1; c &&= 7; [a, b, c]"), "[ 5, 1, 7 ]");
    assert_eq!(value("'b' > 'a' && 10 > 9 && '10' < '9'"), "true");
}

#[test]
fn functions_and_closures() {
    let source = "
        function counter() {
            let count = 0;
            return { up: () => ++count, get value() { return count; } };
        }
        const c = counter();
        c.up(); c.up();
        console.log(c.value);
        function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
        console.log(fib(15));
        const add = (a, b = 10, ...rest) => a + b + rest.length;
        console.log(add(1), add(1, 2, 3, 4));
        console.log(hoisted());
        function hoisted() { return 'hoisted'; }
        var fns = [];
        for (let i = 0; i < 3; i++) fns.push(() => i);
        fns.map(f => f()).join(',');
    ";
    assert_eq!(run(source), "2\n610\n11 5\nhoisted\n0,1,2");
}

#[test]
fn objects_arrays_and_destructuring() {
    let source = "
        const person = { name: 'Ada', born: 1815, langs: ['en', 'fr'] };
        const { name, born: year, langs: [first, ...others], missing = 'none' } = person;
        console.log(name, year, first, others, missing);
        const copy = { ...person, born: 1816 };
        console.log(copy.born, person.born, Object.keys(copy).join());
        const [a, , b = 3] = [1, 2];
        console.log(a, b);
        let x = 1, y = 2;
        [x, y] = [y, x];
        console.log(x, y);
        const nums = [5, 1, 4, 2, 3];
        console.log(nums.slice().sort((p, q) => p - q), nums.filter(n => n % 2).map(n => n * 10), nums.reduce((s, n) => s + n, 0));
        console.log([1, [2, [3, [4]]]].flat(2), nums.indexOf(4), nums.includes(9), Array.from('hey'), [...new Set([1, 1, 2])]);
        console.log(Object.entries({ a: 1, b: 2 }), JSON.stringify({ a: [1, 'two', null, true], b: { c: undefined } }));
        JSON.parse('{\"x\": [1, 2.5, \"three\", {\"y\": null}]}').x[3];
    ";
    assert_eq!(
        run(source),
        "Ada 1815 en [ 'fr' ] none\n1816 1815 name,born,langs\n1 3\n2 1\n[ 1, 2, 3, 4, 5 ] [ 50, 10, 30 ] 15\n[ 1, 2, 3, [ 4 ] ] 2 false [ 'h', 'e', 'y' ] [ 1, 2 ]\n[ [ 'a', 1 ], [ 'b', 2 ] ] {\"a\":[1,\"two\",null,true],\"b\":{}}\n{ y: null }"
    );
}

#[test]
fn classes() {
    let source = "
        class Animal {
            static count = 0;
            legs = 4;
            constructor(name) { this.name = name; Animal.count++; }
            speak() { return `${this.name} makes a sound`; }
            get description() { return `${this.name} (${this.legs} legs)`; }
            static create(name) { return new this(name); }
        }
        class Bird extends Animal {
            legs = 2;
            constructor(name, canFly = true) { super(name); this.canFly = canFly; }
            speak() { return super.speak() + ' and tweets'; }
        }
        const b = new Bird('Robin');
        console.log(b.speak());
        console.log(b.description, b instanceof Bird, b instanceof Animal, Animal.count);
        const d = Animal.create('Rex');
        console.log(d.description, Animal.count, Object.keys(b).join());
        class Quiet extends Bird {}
        new Quiet('Owl', false).canFly;
    ";
    assert_eq!(run(source), "Robin makes a sound and tweets\nRobin (2 legs) true true 1\nRex (4 legs) 2 legs,name,canFly\nfalse");
}

#[test]
fn errors_and_control_flow() {
    let source = "
        function risky(n) {
            if (n > 2) throw new RangeError('too big: ' + n);
            return n;
        }
        const results = [];
        for (const n of [1, 2, 3]) {
            try { results.push(risky(n)); }
            catch (e) { results.push(e.name + ': ' + e.message); }
            finally { results.push('done ' + n); }
        }
        console.log(results.join(' | '));
        outer: for (let i = 0; i < 3; i++) {
            for (let j = 0; j < 3; j++) {
                if (j === 1) continue outer;
                if (i === 2) break outer;
                console.log(i, j);
            }
        }
        let s = '';
        switch (3) { case 1: s += 'one'; case 3: s += 'three'; case 4: s += 'four'; break; default: s += 'other'; }
        console.log(s);
        class MyError extends Error { constructor(m) { super(m); this.name = 'MyError'; } }
        try { throw new MyError('custom'); } catch (e) { console.log(String(e), e instanceof Error); }
        let k = 0; do { k++; } while (k < 5);
        k;
    ";
    assert_eq!(run(source), "1 | done 1 | 2 | done 2 | RangeError: too big: 3 | done 3\n0 0\n1 0\nthreefour\nMyError: custom true\n5");
}

#[test]
fn reports_problems() {
    assert_eq!(run("undefinedThing + 1"), "error: ReferenceError: undefinedThing is not defined");
    assert_eq!(run("const o = {}; o.method()"), "error: TypeError: o.method is not a function");
    assert_eq!(run("let u; u.field"), "error: TypeError: Cannot read properties of undefined (reading 'field')");
    assert_eq!(run("const c = 1; c = 2"), "error: TypeError: Assignment to constant variable.");
    assert_eq!(run("let x = ;"), "error: SyntaxError: line 1: expected an expression, but found ';'");
    assert_eq!(run("throw 'plain'"), "error: Uncaught plain");
    assert_eq!(run("function f() { return f(); } f()"), "error: RangeError: Maximum call stack size exceeded");
    let mut interp = Interp::new();
    interp.max_steps = 10_000;
    assert_eq!(interp.run("while (true) {}").unwrap_err(), "RangeError: the script ran for too long, so it was stopped");
}

#[test]
fn built_ins() {
    assert_eq!(value("Math.max(1, 5, 3) + Math.min() + Math.round(2.5) + Math.floor(-1.5) + Math.abs(-4)"), "Infinity");
    assert_eq!(value("[Math.round(2.5), Math.floor(-1.5), Math.sqrt(16), Math.PI.toFixed(2), (1234.5678).toFixed(1)]"), "[ 3, -2, 4, '3.14', '1234.6' ]");
    assert_eq!(value("[parseInt('42px'), parseFloat('3.5e1x'), Number('0x10'), Number(''), Number('a'), (255).toString(16)]"), "[ 42, 35, 16, 0, NaN, 'ff' ]");
    assert_eq!(value("'  Hello, World  '.trim().toUpperCase().split(', ')"), "[ 'HELLO', 'WORLD' ]");
    assert_eq!(value("['abc'.at(-1), 'abcdef'.slice(-3, -1), 'abc'.padStart(5, '-'), 'a-b-c'.replaceAll('-', '+'), 'aXbX'.replace('X', m => m.toLowerCase())]"), "[ 'c', 'de', '--abc', 'a+b+c', 'axbX' ]");
    assert_eq!(value("const m = new Map([['a', 1]]); m.set('b', 2).set('a', 3); [m.get('a'), m.size, [...m.keys()], m.has('z')]"), "[ 3, 2, [ 'a', 'b' ], false ]");
    assert_eq!(value("new Date(0).toISOString() + ' ' + new Date('2024-02-29T12:30:00Z').getDate()"), "1970-01-01T00:00:00.000Z 29");
    assert_eq!(value("Date.now()"), "1700000000000");
    assert_eq!(value("JSON.stringify({ list: [1, 2], nested: { ok: true } }, null, 2)"), "{\n  \"list\": [\n    1,\n    2\n  ],\n  \"nested\": {\n    \"ok\": true\n  }\n}");
    assert_eq!(value("Object.freeze([1]).push"), "[Function: push]");
    assert_eq!(value("const f = function() { return this.v; }; f.call({ v: 7 }) + f.bind({ v: 1 })() + f.apply({ v: 2 }, [])"), "10");
    assert_eq!(value("encodeURIComponent('a b&c/é') + ' ' + decodeURIComponent('%C3%A9%20')"), "a%20b%26c%2F%C3%A9 é ");
    assert_eq!(value("const it = { [Symbol.iterator]() { let n = 0; return { next: () => ({ done: n >= 3, value: n++ }) }; } }; [...it]"), "[ 0, 1, 2 ]");
    assert_eq!(value("({ a: 1, b: { c: [1, 2] } })"), "{ a: 1, b: { c: [ 1, 2 ] } }");
    assert_eq!(value("a?.b?.c ?? 'none'"), "error: ReferenceError: a is not defined");
    assert_eq!(value("const o = { a: null }; [o.a?.b.c, o.x?.(), o?.['a']]"), "[ undefined, undefined, null ]");
}

#[test]
fn deep_recursion_fits_the_stack() {
    // Genesis gives a program 1 MiB of stack: running in a thread with
    // that much, the deepest calls allowed mustn't overflow it.
    let handle = std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(|| run("function down(n) { return n === 0 ? 0 : 1 + down(n - 1); } [down(140), [1, [2, [3]]].flat(Infinity).length]"))
        .unwrap();
    assert_eq!(handle.join().unwrap(), "[ 140, 3 ]");
}

#[test]
fn regular_expressions() {
    assert_eq!(value("/(\\d+)-(\\d+)/.exec('call 555-1234 now').slice(1)"), "[ '555', '1234' ]");
    assert_eq!(value("'2024-05-06'.replace(/(\\d+)-(\\d+)-(\\d+)/, '$3/$2/$1')"), "06/05/2024");
    assert_eq!(value("'a1b22c333'.match(/\\d+/g)"), "[ '1', '22', '333' ]");
    assert_eq!(value("'one  two\\tthree'.split(/\\s+/)"), "[ 'one', 'two', 'three' ]");
    assert_eq!(value("'Hello World'.replace(/o/g, m => m.toUpperCase())"), "HellO WOrld");
    assert_eq!(value("/^[\\w.]+@\\w+\\.\\w+$/.test('ada@example.com') && !/^\\d+$/.test('12a')"), "true");
    assert_eq!(value("const { groups } = /(?<year>\\d{4})-(?<month>\\d\\d)/.exec('in 2024-05'); `${groups.year}/${groups.month}`"), "2024/05");
    assert_eq!(value("[...'a1b2'.matchAll(/[a-z](\\d)/g)].map(m => m[1] + '@' + m.index)"), "[ '1@0', '2@2' ]");
    assert_eq!(value("const re = /x/g; [re.test('xx'), re.lastIndex, re.test('xx'), re.lastIndex, re.test('xx')]"), "[ true, 1, true, 2, false ]");
    assert_eq!(value("'a,b;c'.split(/([,;])/)"), "[ 'a', ',', 'b', ';', 'c' ]");
    assert_eq!(value("'CamelCaseWords'.replace(/([A-Z])/g, ' $1').trim()"), "Camel Case Words");
    assert_eq!(value("[ 'x'.search(/y/), 'abc'.search(/c/), /a/gi.flags, new RegExp('b+', 'g').source, 'aaa'.replace(/a/gy, 'b') ]"), "[ -1, 2, 'gi', 'b+', 'bbb' ]");
    assert_eq!(value("let x = 10 / 2 / 5; x"), "1");
    assert_eq!(run("/(/"), "error: SyntaxError: line 1: Invalid regular expression: /(/: Unterminated group");
    assert_eq!(value("'price: $30'.replace(/\\$(\\d+)/, (all, n) => '$' + n * 2)"), "price: $60");
}

#[test]
fn promises_and_async() {
    let source = "
        const log = [];
        Promise.resolve(1).then(v => log.push('then ' + v));
        log.push('sync');
        setTimeout(() => log.push('timeout'), 10);
        queueMicrotask(() => log.push('micro'));
        new Promise((resolve, reject) => reject(new Error('nope'))).catch(e => log.push('caught ' + e.message)).finally(() => log.push('finally'));
        const wait = (ms, value) => new Promise(resolve => setTimeout(() => resolve(value), ms));
        async function twice(x) { const a = await wait(5, x); const b = await wait(1, x); return a + b; }
        twice(21).then(v => log.push('async ' + v));
        Promise.all([wait(3, 'a'), 'b', Promise.resolve('c')]).then(v => log.push(v.join('')));
        Promise.allSettled([Promise.reject(1), Promise.resolve(2)]).then(r => log.push(r.map(x => x.status).join()));
        Promise.race([wait(50, 'slow'), wait(2, 'fast')]).then(v => log.push('race ' + v));
        Promise.any([Promise.reject(1), wait(4, 'any')]).then(v => log.push(v));
        setTimeout(() => console.log(log.join(' | ')), 100);
    ";
    // `await` suspends its function, as in browsers, so "async 42" comes
    // when its timers are due (6 ms), not before the other promises.
    assert_eq!(run(source), "sync | then 1 | micro | caught nope | finally | rejected,fulfilled | race fast | abc | any | async 42 | timeout\n7");
    let errors = "
        async function fails() { throw new TypeError('bad'); }
        fails().catch(e => console.log('caught', e.name));
        async function recovers() {
            try { await Promise.reject(new Error('x')); } catch (e) { return 'handled ' + e.message; }
        }
        recovers().then(v => console.log(v));
        const o = { async get(n) { return n * 2; } };
        class C { async m() { return await o.get(4); } }
        new C().m().then(v => console.log('method', v));
        Promise.reject(new Error('lost'));
        const sleep = ms => new Promise(r => setTimeout(r, ms));
        let ticks = 0;
        const id = setInterval(() => { if (++ticks === 3) clearInterval(id); }, 5);
        await sleep(30);
        ticks;
    ";
    assert_eq!(run(errors), "caught TypeError\nhandled x\nmethod 8\nUncaught (in promise) Error: lost\n3");
    assert_eq!(run("const p = new Promise(() => {}); await p"), "error: Error: await is waiting for a promise that nothing will ever settle");
    assert_eq!(value("Promise.resolve(5)"), "Promise { 5 }");
}

#[test]
fn typeof_of_a_missing_name_in_a_module() {
    // A module asking `typeof` of a global that isn't there (as Supabase
    // asks of `crypto`) gets "undefined", not a ReferenceError.
    let mut interp = Interp::new();
    let result = interp.run_module(
        "m.js",
        "globalThis.seen = typeof crypto; globalThis.guard = (\"undefined\" == typeof crypto || void 0 === crypto.subtle); export const x = 1;",
    );
    assert!(result.is_ok(), "{result:?}");
    let value = interp.run_script("seen + ' ' + guard", "check").ok().expect("the check runs");
    assert!(interp.describe(&value).ends_with("undefined true"));
}

#[test]
fn object_literal_after_a_spread_that_has_the_key() {
    // `{...a, x}` where `a` has `x` already: run twice (the second time
    // through the literal's inline cache), the object stays whole.
    assert_eq!(
        value("let out = []; for (let i = 0; i < 3; i++) { const o = { ...{ a: 1, x: 2 }, x: 3, y: i }; out.push(Object.keys(o).join() + ':' + o.x + o.y); for (const k in o) {} } out.join(' ')"),
        "a,x,y:30 a,x,y:31 a,x,y:32"
    );
}
