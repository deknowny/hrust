local out = {}
local total = 0
for i = 0, 199999 do
  local s = string.format("item-%d:%d", i, i * 7 % 13)
  total = total + #s
  if i % 1000 == 0 then out[#out + 1] = s; out[#out + 1] = ";" end
end
out = table.concat(out)
local upper = string.upper(out)
local parts = 0
for p in string.gmatch(upper, "[^;]+") do parts = parts + 1 end
print(total .. " " .. #out .. " " .. parts)
