class Particle {
  constructor(x, y, vx, vy) {
    this.x = x; this.y = y; this.vx = vx; this.vy = vy;
  }
  step(dt) {
    this.x += this.vx * dt;
    this.y += this.vy * dt;
    if (this.x < 0.0 || this.x > 100.0) this.vx = -this.vx;
    if (this.y < 0.0 || this.y > 100.0) this.vy = -this.vy;
  }
  energy() {
    return 0.5 * (this.vx * this.vx + this.vy * this.vy);
  }
}
const ps = [];
for (let i = 0; i < 1000; i++) {
  const f = i;
  ps.push(new Particle(f % 100.0, (f * 7.0) % 100.0, (f % 13.0) - 6.0, (f % 7.0) - 3.0));
}
for (let s = 0; s < 300; s++) for (const p of ps) p.step(0.1);
let e = 0;
for (const p of ps) e += p.energy();
let cx = 0;
for (const p of ps) cx += p.x;
cx /= ps.length;
console.log(`${e.toFixed(3)} ${cx.toFixed(3)}`);
