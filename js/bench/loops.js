// Plain loops and arithmetic on numbers.
let sum = 0;
for (let i = 0; i < 3000000; i++) {
    sum = (sum + i * i) % 1000003;
    if ((i & 1023) === 0) sum ^= i;
}
let k = 0, n = 0;
while (k < 1000000) { n += k % 7 === 0 ? 1 : 0; k++; }
sum + n;
