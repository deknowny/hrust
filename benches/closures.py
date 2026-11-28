def apply(f, n):
    acc = 0
    for i in range(n):
        acc = (acc + f(i)) & 0xFFFFFFFFFFFFFFFF
    return acc

k = 3
a = apply(lambda x: x * k + 1, 1_000_000)
b = sum(x * 2 for x in range(1_000_000) if x % 3 == 0)
c = 0
for x in range(500_000):
    c = (c + (x ^ (x >> 3))) & 0xFFFFFFFFFFFFFFFF
print(a, b, c)
