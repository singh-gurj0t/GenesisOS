class Counter {
  #count = 0; static #instances = 0; static created;
  static { Counter.created = 'yes'; }
  constructor() { Counter.#instances++; }
  #step() { return 1; }
  inc() { this.#count += this.#step(); return this; }
  get value() { return this.#count; }
  set value(v) { this.#count = v; }
  static get instances() { return Counter.#instances; }
  static isCounter(o) { return #count in o; }
}
const c = new Counter().inc().inc();
c.value += 5;
new Counter();
console.log(c.value, Counter.instances, Counter.created, Counter.isCounter(c), Counter.isCounter({}));
try { Counter.prototype.inc.call({}); } catch (e) { console.log(e.constructor.name); }
class Animal { constructor(name) { this.name = name; } speak() { return `${this.name} makes a sound`; } static create(n) { return new this(n); } toString() { return 'Animal ' + this.name; } }
class Dog extends Animal { speak() { return super.speak() + ' (woof)'; } get [Symbol.toStringTag]() { return 'Dog'; } }
const d = Dog.create('Rex');
console.log(d.speak(), String(d), Object.prototype.toString.call(d), d instanceof Animal, Dog.name, typeof Dog);
class MyArray extends Array { sum() { return this.reduce((a, b) => a + b, 0); } }
const m = MyArray.from([1, 2, 3]);
console.log(m.sum(), m instanceof MyArray, m.length, Array.isArray(m), m.map(x => x * 2) instanceof MyArray);
class MyError extends Error { constructor(msg) { super(msg); this.name = 'MyError'; } }
const err = new MyError('bad');
console.log(err instanceof Error, err.message, String(err), err.stack.split('\n')[0]);
const o = { get x() { return 1; }, set x(v) { console.log('set', v); }, ['comp' + 'uted']: 2, method() { return super.toString === Object.prototype.toString; } };
o.x = 5; console.log(o.x, o.computed, o.method());
const anon = class {}; const named = function () {}; const arrow = () => {};
console.log(anon.name, named.name, arrow.name, (class { static m() {} }).m.name);
