function down(n) { return n === 0 ? 0 : 1 + down(n - 1); }
console.log(down(9000));
try { (function f() { f(); })(); } catch (e) { console.log(e.constructor.name, e.message); }
const nested = JSON.parse('['.repeat(5000) + ']'.repeat(5000)); let depth = 0; for (let a = nested; Array.isArray(a) && a.length; a = a[0]) depth++; console.log(depth);
console.log(new Array(100000).fill(1).reduce((a, b) => a + b, 0));
