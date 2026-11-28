local m = {}
local count = 0
local x = 1
for _ = 1, 200000 do
  x = x * 48271 % 2147483647
  local k = x % 50000
  local v = m[k]
  if v == nil then count = count + 1; m[k] = 1 else m[k] = v + 1 end
end
local hits = 0
for k = 0, 99999 do
  local v = m[k]
  if v ~= nil then hits = hits + v end
end
local max = 0
for _, v in pairs(m) do if v > max then max = v end end
print(count .. " " .. hits .. " " .. max)
