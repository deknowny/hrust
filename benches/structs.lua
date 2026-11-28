local Particle = {}
Particle.__index = Particle
function Particle.new(x, y, vx, vy) return setmetatable({x = x, y = y, vx = vx, vy = vy}, Particle) end
function Particle:step(dt)
  self.x = self.x + self.vx * dt
  self.y = self.y + self.vy * dt
  if self.x < 0.0 or self.x > 100.0 then self.vx = -self.vx end
  if self.y < 0.0 or self.y > 100.0 then self.vy = -self.vy end
end
function Particle:energy() return 0.5 * (self.vx * self.vx + self.vy * self.vy) end
local ps = {}
for i = 0, 999 do
  local f = i + 0.0
  ps[#ps + 1] = Particle.new(math.fmod(f, 100.0), math.fmod(f * 7.0, 100.0), math.fmod(f, 13.0) - 6.0, math.fmod(f, 7.0) - 3.0)
end
for _ = 1, 300 do for _, p in ipairs(ps) do p:step(0.1) end end
local e = 0.0
for _, p in ipairs(ps) do e = e + p:energy() end
local cx = 0.0
for _, p in ipairs(ps) do cx = cx + p.x end
cx = cx / #ps
print(string.format("%.3f %.3f", e, cx))
