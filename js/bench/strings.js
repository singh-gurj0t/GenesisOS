// Building strings: +=, templates, join, and reading them back.
let s = '';
for (let i = 0; i < 100000; i++) s += 'ab';
let parts = [];
for (let i = 0; i < 50000; i++) parts.push(`item ${i}: ${i * 2}`);
const joined = parts.join(',');
let count = 0;
for (let i = 0; i < joined.length; i += 7) if (joined.charCodeAt(i) === 44) count++;
const words = joined.split(',').map(w => w.toUpperCase()).filter(w => w.indexOf('7') >= 0);
s.length + joined.length + count + words.length;
