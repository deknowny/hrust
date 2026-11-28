m = {}
x = 1
for _ in range(200_000):
    x = x * 48271 % 2147483647
    k = x % 50_000
    m[k] = m.get(k, 0) + 1
hits = 0
for k in range(100_000):
    v = m.get(k)
    if v is not None:
        hits += v
print(len(m), hits, max(m.values()))
