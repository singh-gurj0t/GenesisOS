// JSON: stringify and parse a structure many times.
const data = [];
for (let i = 0; i < 2000; i++) data.push({ id: i, name: 'user' + i, tags: ['a', 'b', 'c'], score: i * 1.5, active: i % 2 === 0, nested: { x: i, y: [i, i + 1] } });
let total = 0;
for (let r = 0; r < 10; r++) {
    const text = JSON.stringify(data);
    const back = JSON.parse(text);
    total += text.length + back.length + back[r].nested.y[1];
}
total;
