const log = [];
const tick = (v) => Promise.resolve(v);
async function a() { log.push('a1'); await null; log.push('a2'); await tick(); log.push('a3'); return 'A'; }
async function b() { log.push('b1'); try { await Promise.reject(new Error('no')); } catch (e) { log.push('b caught ' + e.message); } finally { log.push('b finally'); } }
a().then(v => log.push('a done ' + v));
b();
Promise.resolve().then(() => log.push('p1')).then(() => log.push('p2'));
log.push('sync');
async function* agen() { yield 1; await null; yield 2; }
(async () => {
  const seen = [];
  for await (const x of agen()) seen.push(x);
  for await (const y of [Promise.resolve('p'), 'q']) seen.push(y);
  log.push('for await ' + seen.join());
  const results = await Promise.all([1, tick(2), new Promise(r => setTimeout(() => r(3), 5))]);
  log.push('all ' + results.join());
  try { await Promise.any([Promise.reject(1), Promise.reject(2)]); } catch (e) { log.push(e.constructor.name + ' ' + e.errors.join()); }
  const settled = await Promise.allSettled([tick(1), Promise.reject('x')]);
  log.push(settled.map(s => s.status).join());
  const { promise, resolve } = Promise.withResolvers(); setTimeout(() => resolve('later'), 1); log.push(await promise);
  console.log(log.join(' | '));
})();
