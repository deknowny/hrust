out = []
total = 0
for i in range(200_000):
    s = f"item-{i}:{i * 7 % 13}"
    total += len(s)
    if i % 1000 == 0:
        out.append(s)
        out.append(";")
out = "".join(out)
upper = out.upper()
parts = len([p for p in upper.split(";") if p])
print(total, len(out), parts)
