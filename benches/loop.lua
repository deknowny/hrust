local acc = 0
local i = 0
while i < 10000000 do
  if i % 3 == 0 or i % 5 == 0 then acc = acc + i end
  i = i + 1
end
print(math.tointeger(acc))
