// Reading and writing properties, and calling methods on prototypes.
function Point(x, y) { this.x = x; this.y = y; }
Point.prototype.add = function (other) { return new Point(this.x + other.x, this.y + other.y); };
Point.prototype.length2 = function () { return this.x * this.x + this.y * this.y; };
let p = new Point(0, 0);
const step = new Point(1, 2);
let total = 0;
for (let i = 0; i < 300000; i++) {
    p = p.add(step);
    total += p.length2() % 97;
}
const o = { a: 1, b: 2, c: 3, d: 4 };
for (let i = 0; i < 1000000; i++) {
    o.a = o.b + o.c;
    o.d = o.a - o.b;
    o.c = o.d + 1;
}
total + o.a + o.d;
