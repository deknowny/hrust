acc = 0
i = 0
while i < 10_000_000:
    if i % 3 == 0 or i % 5 == 0:
        acc = (acc + i) & 0xFFFFFFFFFFFFFFFF
    i += 1
print(acc)
