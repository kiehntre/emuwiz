"""Same run() over the headless host (many cores): bindings come from the calibration result, not from hand-written maps."""
import sys,os,json; sys.path.insert(0,os.path.join(os.path.dirname(os.path.abspath(__file__)),"../poc")); from lrprobe import *; from universal import *
D=sys.argv[1]; C=json.load(open(sys.argv[2])); Rm=json.load(open(SC+"/roms/roms.json")); out=[]
for r in C:
    f=[x for x in r.get("found",[]) if x["write_seen_by_game"]]
    if not f: continue
    x=f[0]; hw=r["hw_addr"]; z=x["size"]; base=hw-x["offset"]
    h=Host(f"{D}/{r['core']}_libretro.so","/tmp/roms/"+r["rom"])
    try:
        h.start(); b=Bound(h.cmd,x["space"],0,x["layout"],base,z,{"read","write","frames"}); u=run(b,hw,Rm[r["rom"]]["order"],"headless host"); u.update(core=r["core"],version=r["version"],system=r["system"],hw_base=hex(base),layout=x["layout"],space=x["space"])
    except Exception as e: u={"core":r["core"],"system":r["system"],"error":repr(e)}
    h.close(); out.append(u)
json.dump(out,open(sys.argv[3],"w"),indent=1); ok=[u for u in out if u.get("pattern_at_hw_address") and u.get("u16_counter_found") and u.get("write_seen_by_game")]
print(len(out),"tested",len(ok),"pass; not pass:",[u for u in out if u not in ok]); print(sorted({u["system"] for u in ok}))
