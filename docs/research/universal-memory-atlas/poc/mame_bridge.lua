-- Research only: same text commands as lrhost, over a loopback socket inside a private network namespace.
local cpu=manager.machine.devices[":maincpu"]; local sp=cpu.spaces["program"]; local s=emu.file("rw"); local buf=""; local f=0; local hold=false; local want=0; local fz={}
s:open("socket.127.0.0.1:"..os.getenv("EX4_PORT"))
local function reply(t) s:write(t.."\n") end
local function handle(l)
  local a,n=l:match("^read bus (%x+) (%d+)"); if a then local t={} a=tonumber(a,16); for i=0,tonumber(n)-1 do t[#t+1]=string.format("%02x",sp:readv_u8(a+i)) end return reply('{"ok":true,"hex":"'..table.concat(t)..'"}') end
  local b,h=l:match("^write bus (%x+) (%x+)"); if b then b=tonumber(b,16); for i=0,#h/2-1 do sp:writev_u8(b+i,tonumber(h:sub(2*i+1,2*i+2),16)) end return reply('{"ok":true}') end
  b,h=l:match("^freeze bus (%x+) (%x+)"); if b then fz[#fz+1]={tonumber(b,16),tonumber(h,16)} return reply('{"ok":true}') end
  if l:match("^thaw") then fz={} return reply('{"ok":true}') end
  n=l:match("^frames (%d+)"); if n then want=f+tonumber(n) return end
  if l:match("^pc") then return reply(string.format('{"ok":true,"pc":%d}',cpu.state["CURPC"] and cpu.state["CURPC"].value or cpu.state["PC"].value)) end
  if l:match("^info") then return reply(string.format('{"ok":true,"system":"%s","cpu":"%s","endian":"%s","frame":%d}',manager.machine.system.name,cpu.shortname,sp.endianness and tostring(sp.endianness) or "?",f)) end
  reply('{"ok":false}')
end
emu.register_frame_done(function() f=f+1; for _,z in ipairs(fz) do sp:writev_u8(z[1],z[2]) end
  if want>0 then if f>=want then want=0; reply('{"ok":true,"frame":'..f..'}') else return end end
  for k=1,4000 do local r=s:read(4096); if r and #r>0 then buf=buf..r; while true do local i=buf:find("\n"); if not i then break end; local l=buf:sub(1,i-1); buf=buf:sub(i+1); handle(l) end end; if want>0 then return end end
end)
