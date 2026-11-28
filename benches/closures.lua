local function apply(f, n)
  local acc = 0
  for i = 0, n - 1 do acc = acc + f(i) end
  return acc
end
local k = 3
local a = apply(function(x) return x * k + 1 end, 1000000)
local b = 0
for x = 0, 999999 do if x % 3 == 0 then b = b + x * 2 end end
local c = 0
for x = 0, 499999 do c = c + (x ~ (x >> 3)) end
print(a .. " " .. b .. " " .. c)
