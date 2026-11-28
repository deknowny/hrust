m = {}
x = 1
M = 0xFFFFFFFFFFFFFFFF
for _ in range(200_000):
    x = (x * 6364136223846793005 + 1442695040888963407) & M
    k = x % 50_000
    m[k] = m.get(k, 0) + 1
hits = 0
for k in range(100_000):
    v = m.get(k)
    if v is not None:
        hits += v
print(len(m), hits, max(m.values()))
