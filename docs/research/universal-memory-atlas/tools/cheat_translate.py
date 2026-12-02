"""Discovered value -> native cheat code, executed by each core's OWN cheat engine (retro_cheat_set). The game ROM confirms the effect."""
import sys,os,json; sys.path.insert(0,os.path.join(os.path.dirname(os.path.abspath(__file__)),"../poc")); from lrprobe import *
D=sys.argv[1]; fl=sys.argv[2]; C=json.load(open(sys.argv[3])); Rm=json.load(open(SC+"/roms/roms.json"))
def enc(s,a,v):
    return {"MD":[f"{a:06X}:{v:02X}00",f"{a:06X}:{v:04X}"],"SNES":[f"{a:06X}{v:02X}",f"{a:06X}={v:02X}"],"GB":[f"01{v:02X}{a&255:02X}{a>>8:02X}"],"GBC":[f"01{v:02X}{a&255:02X}{a>>8:02X}"],"NES":[f"{a:04X}:{v:02X}",f"{a:04X}-{v:02X}"],"SMS":[f"00{a:04X}:{v:02X}",f"00{a>>8:02X}-{a&255:02X}{v:02X}",f"{a:04X}:{v:02X}"],"GG":[f"00{a:04X}:{v:02X}",f"{a:04X}:{v:02X}"],"GBA":[f"3{a:07X} 00{v:02X}".replace("303","303"),f"{a:08X}:{v:02X}"],"PCE":[f"{a:06X}:{v:02X}"],"PS1":[f"30{a&0xffffff:06X} 00{v:02X}"]}.get(s,[])
out=[]
for r in C:
    x=[f for f in r.get("found",[]) if f["write_seen_by_game"]]
    if not x: continue
    x=x[0]; L=ORD[x["layout"]]
    for code in enc(r["system"],r["hw_addr"]+0x20,0x5a):
        h=Host(f"{D}/{r['core']}_libretro.so","/tmp/roms/"+r["rom"])
        try:
            h.start(); h.cmd("frames 400"); b=h.read(x["space"],L(x["offset"]+0x21),1)[0]; h.cmd("cheat 0 "+code.replace(" ","+")); h.cmd("frames 20"); a=h.read(x["space"],L(x["offset"]+0x21),1)[0]; ok=(b,a)==(0,1)
        except Exception as e: ok=repr(e)
        h.close(); out.append({"system":r["system"],"core":r["core"],"code":code,"works":ok})
        if ok is True: break
json.dump(out,open(fl,"w"),indent=1)
for s in sorted({o["system"] for o in out}): print(s,[(o["core"],o["code"]) for o in out if o["system"]==s and o["works"] is True],"NO:",sorted({o["core"] for o in out if o["system"]==s}-{o["core"] for o in out if o["system"]==s and o["works"] is True}))
