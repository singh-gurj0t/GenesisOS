// Array methods: push, map, filter, reduce, sort, indexOf, slice.
const a = [];
for (let i = 0; i < 200000; i++) a.push((i * 7919) % 10007);
let total = 0;
for (let r = 0; r < 5; r++) {
    const b = a.map(x => x * 2).filter(x => x % 3 === 0);
    total += b.reduce((s, x) => s + x, 0) % 1000;
    total += a.indexOf(r * 100);
}
const sorted = a.slice(0, 50000).sort((x, y) => x - y);
let ok = true;
for (let i = 1; i < sorted.length; i++) if (sorted[i - 1] > sorted[i]) ok = false;
total + (ok ? 1 : 0) + sorted[25000];
