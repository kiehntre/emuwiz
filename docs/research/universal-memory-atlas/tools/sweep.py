"""Every installed core: load in the sandbox with no content and with synthetic blobs named by its own extensions; record what memory it really exposes."""
import sys,os,json; sys.path.insert(0,os.path.join(os.path.dirname(os.path.abspath(__file__)),"../poc")); from lrprobe import *
from concurrent.futures import ThreadPoolExecutor
D,out=sys.argv[1:3]; B=SC+"/roms/blob"; os.makedirs(B,exist_ok=True)
def blob(e):
    p=f"{B}/b.{e}"
    if not os.path.exists(p): open(p,"wb").write({"p":b"\1\0"}.get(e,b"")+b"\0"*(4096 if e in("a26","vec","col","int","o2","chf","bin","min") else 65536))
    return "/tmp/roms/blob/b."+e
CAL={"gb":"cal.gb","gbc":"cal.gbc","gba":"cal.gba","nes":"cal.nes","sfc":"cal.sfc","smc":"cal.sfc","md":"cal.md","sms":"cal.sms","gg":"cal.gg","pce":"cal.pce","a26":"cal.a26","exe":"cal.exe","z64":"cal.z64"}
def one(p):
    c=os.path.basename(p)[:-12]; r={"core":c,"tries":[]}; todo=[]; h=Host(p,"-",timeout=12)
    try: h.start()
    except Exception as e: r["no_content"]=f"{type(e).__name__} {e}"
    else: r["no_content"]=h.log[-1]["ok"]
    inf=h.log[0] if h.log else {}; h.close()
    r.update(name=inf.get("name"),version=inf.get("version"),ext=inf.get("ext"))
    ex=[e.lower() for e in (inf.get("ext") or "").split("|") if e and len(e)<8 and "/" not in e]; pref=[e for e in ex if e in CAL]; skip={"cue","chd","m3u","ccd","toc","zip","7z","pbp","iso","bat","conf","vfl","lst"}
    todo=["/tmp/roms/"+CAL[e] for e in pref[:1]] or [blob(e) for e in [e for e in ex if e not in skip][:3]]
    if r["no_content"] is True: todo.append("-")
    for rom in todo:
        t={"rom":os.path.basename(rom)}; h=Host(p,rom,timeout=12)
        try:
            l=h.start(); t["load"]=l
            if l["ok"]: h.cmd("frames 30"); t["ran"]=True; t["regions"]=h.cmd("regions"); t["state"]=h.cmd("state")
        except Exception as e: t["error"]=f"{type(e).__name__} {e}"; t["reached"]=h.log[-1]["stage"] if h.log else None
        h.close(); r["tries"].append(t)
        if t.get("regions") and (any(i["data"] and i["size"] for i in t["regions"]["ids"]) or any(d["ptr"] for d in t["regions"]["map"])): break
    return r
P=sorted(os.path.join(D,x) for x in os.listdir(D) if x.endswith("_libretro.so"))
with ThreadPoolExecutor(3) as e: R=list(e.map(one,P))
json.dump(R,open(out,"w"),indent=1)
def best(r): return next((t for t in reversed(r["tries"]) if t.get("regions")),None)
n=[r for r in R if best(r)]; print(len(R),"cores; ran:",len(n));
for nm,f in(("system_ram",lambda t:t["regions"]["ids"][2]["data"] and t["regions"]["ids"][2]["size"]>0),("map",lambda t:any(d["ptr"] for d in t["regions"]["map"])),("state",lambda t:t.get("state",{}).get("ok"))): print(nm,sum(1 for r in n if f(best(r))))
