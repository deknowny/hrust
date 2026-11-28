let out = "";
let total = 0;
for (let i = 0; i < 200000; i++) {
  const s = `item-${i}:${(i * 7) % 13}`;
  total += s.length;
  if (i % 1000 === 0) out += s + ";";
}
const upper = out.toUpperCase();
const parts = upper.split(";").filter((p) => p.length > 0).length;
console.log(`${total} ${out.length} ${parts}`);
