local x = 7
local v = {}
for i = 1, 300000 do
  x = x * 48271 % 2147483647
  v[i] = x >> 8
end
local a = {}
for i = 1, #v do a[i] = v[i] end
table.sort(a)
local b = {}
for i = 1, #v do b[i] = {v[i] % 1000, i, v[i]} end
table.sort(b, function(p, q) if p[1] ~= q[1] then return p[1] < q[1] end return p[2] < q[2] end)
local d = {}
for i = 1, #a do if #d == 0 or d[#d] ~= a[i] then d[#d + 1] = a[i] end end
print(#d .. " " .. d[1] .. " " .. d[#d] .. " " .. (b[1][3] % 1000))
