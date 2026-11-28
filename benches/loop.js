let acc = 0;
let i = 0;
while (i < 10000000) {
  if (i % 3 === 0 || i % 5 === 0) acc += i;
  i += 1;
}
console.log(String(acc));
