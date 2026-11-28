function apply(f, n) {
  let acc = 0;
  for (let i = 0; i < n; i++) acc += f(i);
  return acc;
}
const k = 3;
const a = apply((x) => x * k + 1, 1000000);
let b = 0;
for (let x = 0; x < 1000000; x++) if (x % 3 === 0) b += x * 2;
let c = 0;
for (let x = 0; x < 500000; x++) c += x ^ (x >> 3);
console.log(`${a} ${b} ${c}`);
