CONFIG = """
web  = 4 cpu, 2048 mb
db   = 8 cpu, 16384 mb
jobs = 2 cpu, 1024 mb
"""

total_cpu = 0
services = {}
for line in [l for l in CONFIG.splitlines() if l.strip()]:
    name, spec = line.split("=", 1)
    parts = [int(p.strip().split(" ")[0]) for p in spec.split(",")]
    total_cpu += parts[0]
    services[name.strip()] = (parts[0], parts[1])
for name in sorted(services):
    cpu, mb = services[name]
    print(f"{name:<5} {cpu:>2} cpu {mb:>6} MB")
print(f"total {total_cpu} cpu")
