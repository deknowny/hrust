let x = 7;
const v = [];
for (let i = 0; i < 300000; i++) {
  x = (x * 48271) % 2147483647;
  v.push(Math.floor(x / 256));
}
const a = v.slice().sort((p, q) => p - q);
const b = v.slice().sort((p, q) => (p % 1000) - (q % 1000));
const d = [];
for (const e of a) if (d.length === 0 || d[d.length - 1] !== e) d.push(e);
console.log(`${d.length} ${d[0]} ${d[d.length - 1]} ${b[0] % 1000}`);
