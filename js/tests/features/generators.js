function* count(n) { for (let i = 0; i < n; i++) { const sent = yield i; if (sent) console.log('sent', sent); } return 'done'; }
const g = count(3);
console.log(JSON.stringify([g.next(), g.next('x'), g.next(), g.next(), g.next()]));
function* inner() { yield 1; yield 2; return 3; }
function* outer() { const r = yield* inner(); yield r; yield* [4, 5]; }
console.log([...outer()].join());
function* withFinally() { try { yield 1; yield 2; } finally { console.log('cleanup'); } }
for (const v of withFinally()) { console.log('got', v); break; }
const t = withFinally(); t.next();
try { t.throw(new Error('boom')); } catch (e) { console.log('caught', e.message); }
const r = withFinally(); r.next(); console.log(JSON.stringify(r.return(9)));
function* fib() { let [a, b] = [0, 1]; for (;;) { yield a; [a, b] = [b, a + b]; } }
const out = []; for (const f of fib()) { if (f > 50) break; out.push(f); } console.log(out.join(' '));
const obj = { *[Symbol.iterator]() { yield 'a'; yield 'b'; } };
console.log(Array.from(obj), Object.prototype.toString.call(count(1)));
class Tree { constructor(v, kids = []) { this.v = v; this.kids = kids; } *[Symbol.iterator]() { yield this.v; for (const k of this.kids) yield* k; } }
console.log([...new Tree(1, [new Tree(2, [new Tree(3)]), new Tree(4)])].join());
