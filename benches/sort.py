x = 7
M = 0xFFFFFFFFFFFFFFFF
v = []
for _ in range(300_000):
    x = (x * 6364136223846793005 + 1442695040888963407) & M
    v.append(x >> 40)
a = sorted(v)
b = sorted(v, key=lambda k: k % 1000)
a = sorted(set(a))
print(len(a), a[0], a[-1], b[0] % 1000)
