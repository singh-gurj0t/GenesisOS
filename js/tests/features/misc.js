outer: for (let i = 0; i < 3; i++) { inner: for (let j = 0; j < 3; j++) { if (j === 1) continue outer; if (i === 2) break outer; console.log('ij', i, j); } }
block: { console.log('in block'); break block; }
function tag(strings, ...values) { const same = strings === last; last = strings; return strings.raw.join('|') + '#' + values.join(',') + '#' + (same ? 'same' : 'new'); }
let last; function make(x) { return tag`a${x}b\n${x * 2}c`; }
console.log(make(1), make(2));
const big = 2n ** 100n; console.log(big.toString(), (big % 97n).toString(), typeof big, BigInt.asIntN(8, 255n).toString(), 10n > 9, 5n == 5);
const sym = Symbol('desc'); const so = { [sym]: 1, a: 2 }; console.log(sym.toString(), sym.description, Object.keys(so), Object.getOwnPropertySymbols(so).length);
const { a = 1, b: { c = 2 } = {}, ...rest } = { d: 4, e: 5 }; console.log(a, c, JSON.stringify(rest));
const [x, , y = 3, ...zs] = 'hello'; console.log(x, y, zs.join(''));
console.log(null ?? 'n', 0 ?? 'z', undefined?.x, ({ f: null }).f?.(), [1, 2]?.[1]);
let q = null; q ??= 1; q ||= 2; q &&= 3; console.log(q);
const p = new Proxy({}, { get: (t, k) => typeof k === 'string' ? k.toUpperCase() : undefined, has: () => true, ownKeys: () => ['z', 'y'], getOwnPropertyDescriptor: () => ({ value: 1, enumerable: true, configurable: true }) });
console.log(p.hello, 'anything' in p, Object.keys(p).join(), Reflect.ownKeys(p).length);
console.log(Reflect.apply(Math.max, null, [1, 5, 3]), Reflect.construct(Date, [0]).getTime(), Reflect.has({ a: 1 }, 'a'));
const wm = new WeakMap(); const key = {}; wm.set(key, 'v'); console.log(wm.get(key), wm.has({}), new WeakRef(key).deref() === key);
const buf = new ArrayBuffer(8); const view = new DataView(buf); view.setUint16(0, 0x1234); view.setFloat32(4, 1.5, true);
const u8 = new Uint8Array(buf); console.log(Array.from(u8).join(), view.getUint16(0, true), new Float32Array(buf, 4, 1)[0]);
const i16 = Int16Array.from([1, -2, 40000]); console.log(i16.join(), i16.subarray(1).length, new Uint8ClampedArray([300, -5, 1.5])[0], [...new Uint8Array([3, 1, 2]).sort()].join());
console.log('2024-01-15'.match(/(?<y>\d{4})-(?<m>\d\d)/).groups.m, 'a1b2c3'.replace(/(?<=[a-z])\d/g, '#'), /\u{1F600}/u.test('\u{1F600}'), 'x'.padEnd(3, 'ab'));
const sticky = /foo/y; sticky.lastIndex = 3; console.log(sticky.test('barfoo'), sticky.lastIndex, [...'a-b_c'.matchAll(/[a-z]/g)].map(m => m.index).join());
console.log(JSON.stringify({ d: new Date(Date.UTC(2020, 1, 29, 12)) }), new Date('2020-02-29T12:00:00Z').getUTCDay(), Date.UTC(2000, 0, 1));
console.log(JSON.stringify([new Map([[1, 'a']]).size, [...new Set([3, 1, 3])], Object.fromEntries([['k', 1]]), Object.groupBy([1, 2, 3], n => n % 2 ? 'odd' : 'even')]));
console.log(typeof globalThis, [10, 1, 2].toSorted().join(), [1, 2, 3].at(-1), [[1, [2]], 3].flat(Infinity).join());
console.log(new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).format(1234.5), (1234567.891).toLocaleString('en-US'), new Intl.NumberFormat('en', { maximumFractionDigits: 1 }).format(0.25));
console.log(Number('0x1f'), (0.1).toFixed(20), (1e21).toString(), (255).toString(2), parseInt('z', 36), Number.MAX_SAFE_INTEGER + 2);
console.log([3, 1, 2].findLast(n => n > 1), Array.prototype.includes.call('abc', 'b'), Object.entries('ab').join(';'), String.raw`a\tb`);
console.log(new Date(Date.UTC(2026, 11, 1, 15, 4, 5)).toUTCString(), new Date(0).toISOString(), new Date('Dec 1, 2026 10:00 GMT').getTime());
console.log([1, 2, 3].map(String).join(), Array.from({ length: 3 }, (_, i) => i * i).join(), Object.assign({}, null, { a: 1 }).a);
const it = [1, 2, 3, 4].values().filter(n => n % 2 === 0).map(n => n * 10); console.log(it.toArray().join());
console.log(Math.round(-2.5), Math.round(2.5), Math.max(), Math.hypot(3, 4), Math.sign(-0) === 0, Object.is(-0, 0), (-0).toString());
