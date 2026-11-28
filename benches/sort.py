x = 7
v = []
for _ in range(300_000):
    x = x * 48271 % 2147483647
    v.append(x >> 8)
a = sorted(v)
b = sorted(v, key=lambda k: k % 1000)
a = sorted(set(a))
print(len(a), a[0], a[-1], b[0] % 1000)
