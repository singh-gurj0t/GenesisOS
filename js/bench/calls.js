// Function calls: recursion, and many small calls.
function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
function add(a, b) { return a + b; }
function twice(f, x) { return f(f(x, 1), 1); }
let s = fib(25);
for (let i = 0; i < 300000; i++) s = twice(add, s) % 1000;
s;
