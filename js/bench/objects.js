// Making objects and classes, and reading them with keys and entries.
class Vec { constructor(x, y) { this.x = x; this.y = y; } plus(o) { return new Vec(this.x + o.x, this.y + o.y); } get size() { return this.x + this.y; } }
let v = new Vec(0, 0);
for (let i = 0; i < 200000; i++) v = v.plus(new Vec(1, 1));
let total = v.size;
for (let i = 0; i < 50000; i++) {
    const o = { a: i, b: i + 1, c: i + 2 };
    for (const k in o) total += o[k] % 3;
    total += Object.keys(o).length;
}
const m = new Map();
for (let i = 0; i < 50000; i++) m.set('k' + (i % 1000), i);
for (const [key, value] of m) total += value % 10;
total;
