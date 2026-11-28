const m = new Map();
let x = 1;
for (let i = 0; i < 200000; i++) {
  x = (x * 48271) % 2147483647;
  const k = x % 50000;
  m.set(k, (m.get(k) || 0) + 1);
}
let hits = 0;
for (let k = 0; k < 100000; k++) {
  const v = m.get(k);
  if (v !== undefined) hits += v;
}
let max = 0;
for (const v of m.values()) if (v > max) max = v;
console.log(`${m.size} ${hits} ${max}`);
