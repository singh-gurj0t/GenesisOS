// Closures: making them, and calling them.
function counter() { let n = 0; return { inc: () => ++n, get: () => n }; }
let total = 0;
for (let i = 0; i < 100000; i++) {
    const c = counter();
    c.inc(); c.inc();
    total += c.get();
}
const adders = [];
for (let i = 0; i < 1000; i++) adders.push(x => x + i);
for (let r = 0; r < 300; r++) for (let i = 0; i < adders.length; i++) total = adders[i](total) % 100000;
total;
