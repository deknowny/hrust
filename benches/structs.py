class Particle:
    __slots__ = ("x", "y", "vx", "vy")

    def __init__(self, x, y, vx, vy):
        self.x, self.y, self.vx, self.vy = x, y, vx, vy

    def step(self, dt):
        self.x += self.vx * dt
        self.y += self.vy * dt
        if self.x < 0.0 or self.x > 100.0:
            self.vx = -self.vx
        if self.y < 0.0 or self.y > 100.0:
            self.vy = -self.vy

    def energy(self):
        return 0.5 * (self.vx * self.vx + self.vy * self.vy)


ps = []
for i in range(1000):
    f = float(i)
    ps.append(Particle(f % 100.0, (f * 7.0) % 100.0, (f % 13.0) - 6.0, (f % 7.0) - 3.0))
for _ in range(300):
    for p in ps:
        p.step(0.1)
e = sum(p.energy() for p in ps)
cx = sum(p.x for p in ps) / len(ps)
print(f"{e:.3f} {cx:.3f}")
