// Regular expressions: test, match, replace and split on text.
let text = '';
for (let i = 0; i < 2000; i++) text += 'user' + i + '@example.com, id=' + (i * 37) + '; ';
let total = 0;
for (let r = 0; r < 5; r++) {
    total += (text.match(/\w+@\w+\.com/g) || []).length;
    total += text.replace(/id=(\d+)/g, (m, n) => 'n' + n.length).length;
    total += text.split(/;\s*/).length;
    const re = /id=(\d+)/g;
    let m;
    while ((m = re.exec(text)) !== null) total += m[1].length;
}
for (let i = 0; i < 20000; i++) if (/^user\d+$/.test('user' + i)) total++;
total;
