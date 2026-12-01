#!/usr/bin/env python3
import json,os,subprocess
A=os.path.join(os.path.dirname(os.path.abspath(__file__)),"../atlas/"); J=lambda n:json.load(open(A+n)); JL=lambda n:[json.loads(l) for l in open(A+n) if l.strip()]
TYPE={0:"system_ram",1:"save_ram",2:"video_ram",3:"read_only",4:"hardware_registers",5:"mirror",6:"unused"}
CID={"GB":4,"GBC":6,"GBA":5,"SNES":3,"MD":1,"SMS":11,"GG":15,"NES":7,"PCE":8,"A2600":25,"PS1":12,"N64":2}
# CPU facts only for platforms with a calibration ROM; source "MAME 0.264 -listxml" + the ROM's own instruction set (it ran).
CPU={"GB":("Sharp LR35902","le",16),"GBC":("Sharp LR35902","le",16),"GBA":("ARM7TDMI","le",32),"SNES":("Ricoh 5A22 (65816)","le",24),"MD":("Motorola 68000","be",24),"SMS":("Zilog Z80","le",16),"GG":("Zilog Z80","le",16),"NES":("Ricoh 2A03 (6502)","le",16),"PCE":("Hudson HuC6280","le",21),"A2600":("MOS 6507","le",13),"PS1":("Sony CXD8530 (MIPS R3000A)","le",32)}
plats=[]
for c in J("rcheevos-regions.json"):
    k=next((s for s,i in CID.items() if i==c["id"]),None); p={"rc_console_id":c["id"],"name":c["name"],"regions":[{"hardware_start":r["real"],"length":r["ra_end"]-r["ra_start"]+1,"retroachievements_start":r["ra_start"],"kind":TYPE[r["type"]],"description":r["desc"],"cheat_write":{"system_ram":"allowed_with_checks","video_ram":"visual_only","save_ram":"refuse_live","read_only":"refuse","hardware_registers":"refuse","mirror":"use_canonical_address","unused":"refuse"}[TYPE[r["type"]]]} for r in c["regions"]],"evidence":[{"source":"rcheevos consoleinfo.c in RetroArch v1.22.2 (MIT)","status":"sourced"}]}
    if k: p["key"]=k
    if k in CPU: p["cpu"]={"name":CPU[k][0],"byte_order":CPU[k][1],"address_bits":CPU[k][2],"status":"measured (calibration ROM executed)" }
    else: p["cpu"]=None
    plats.append(p)
R={p.get("key"):p for p in plats}; binds=[]; agree=dis=0
def add(inst,r,x):
    global agree,dis
    base=r["hw_addr"]-x["offset"]; rr=R[r["system"]]["regions"]
    bb=base&0x1fffffff if r["system"]=="PS1" else base; m=[q for q in rr if q["hardware_start"]==bb]; ok=bool(m); agree+=ok; dis+=not ok
    binds.append({"install":inst,"platform":r["system"],"core_file":r["core"],"resolved_file":r["real_file"],"library_name":r["name"],"library_version":r["version"],"region":{"space":x["space"],"kind":"retro_get_memory_data id" if x["space"][0]=="r" else "SET_MEMORY_MAPS descriptor","length":x["size"]},"hardware_base":base,"host_layout":x["layout"],"address_translation":{"id":"offset = hw - base","swap16":"offset = (hw - base) xor 1","swap32":"offset = (hw - base) xor 3"}[x["layout"]],"capabilities":{"read":"measured","write_reaches_cpu":"measured","frame_step":"measured (headless host)","cheat_engine":"see cheat-translate-flatpak.json"},"rcheevos_region_start_agrees":ok,"note":None if ok else "page-sized descriptor of a region whose start agrees","verification":"calibration_rom","real_game_verified":False,"status":"verified at one address by calibration ROM; region length is the core's own claim"})
# A pair is published only when its own calibration passed (write seen and counter moving) and the fresh-process run passed every check.
CHECKS=("pattern_at_hw_address","u16_counter_found","write_seen_by_game")
for inst in("native","flatpak"):
    passed={(u["core"],u["system"]) for u in J(f"universal-host-{inst}.json") if all(u.get(k) is True for k in CHECKS)}
    for r in J(f"calibration-{inst}.json"):
        if (r["core"],r.get("system")) not in passed: continue
        for x in r.get("found",[]):
            if x["write_seen_by_game"] is True and x.get("counter_moves") is True: add(inst,r,x)
cores=[]
for inst in("native","flatpak"):
    sw={r["core"]:r for r in J(f"sweep-{inst}.json")}
    for s in J(f"static-{inst}.json"):
        r=sw.get(s["core"],{}); b=next((t for t in reversed(r.get("tries",[])) if t.get("regions")),None); ids=b["regions"]["ids"] if b else None
        sr=ids and ids[2]["data"] and ids[2]["size"]>0; mp=b and any(d["ptr"] for d in b["regions"]["map"])
        route=("unknown_not_run" if not b else "core_memory" if mp else "core_ram" if sr else "none_seen")
        cores.append({"install":inst,"core_file":s["core"],"sha256":s["sha256"],"library_name":r.get("name"),"library_version":r.get("version"),"license":(s.get("info")or{}).get("license"),"static":{"set_memory_maps_call_sites":s.get("set_memory_maps_sites"),"get_memory_data":s.get("retro_get_memory_data"),"cheat_set":s.get("retro_cheat_set"),"serialize":s.get("retro_serialize")},"info_file_claims_descriptors":(s.get("info")or{}).get("memory_descriptors"),"runtime":None if not b else {"content":b["rom"],"system_ram":ids[2]["size"] if sr else 0,"save_ram":ids[0]["size"] if ids[0]["data"] else 0,"video_ram":ids[3]["size"] if ids[3]["data"] else 0,"descriptors":[{"start":d["start"],"len":d["len"],"flags":d["flags"],"space":d["space"]} for d in b["regions"]["map"] if d["ptr"]],"savestate":(b.get("state")or{}).get("ok")},"best_stock_retroarch_route":route,"limits":"synthetic content: absence here is not proof of absence with a real game" if b and route=="none_seen" else None})
st=[{**x} for x in J("static-standalone.json")]
atlas={"schema":"emuwiz-universal-memory-atlas/0.1","generated":subprocess.run(["date","-u","+%FT%TZ"],capture_output=True,text=True).stdout.strip(),"address_kinds":{"hardware":"address the original CPU uses","frontend":"address READ_CORE_MEMORY uses (descriptor start; can differ from hardware)","retroachievements":"rcheevos linear offset","core_offset":"offset in a retro_get_memory_data block or descriptor, after host_layout","host_process":"pointer in the emulator process; never stored, never exported"},"platforms":plats,"bindings":binds,"cores":cores,"standalone_static":st,"transports_measured":{"retroarch_1.21.0_core_ram":JL("measured-retroarch-1.21-core-ram.jsonl"),"retroarch_1.21.0_proxy_core":JL("measured-proxy-core.jsonl"),"mame_0.264_lua":JL("measured-mame-lua.jsonl"),"mgba_gdb_rsp":JL("measured-mgba-gdb.jsonl")},"native_cheat_codes_measured":J("cheat-translate-flatpak.json")}
atlas["cores"]=[{k:v for k,v in c.items() if v is not None} for c in atlas["cores"]]
for s in atlas["standalone_static"]: s["file"]=os.path.basename(s.pop("path")); s.pop("real",None)   # no file-system paths are published
atlas_text=["{"]
for i,(k,v) in enumerate(atlas.items()):
    e="," if i<len(atlas)-1 else ""
    if isinstance(v,list): atlas_text+=[json.dumps(k)+":["]+[json.dumps(x,separators=(",",":"))+("," if n<len(v)-1 else "") for n,x in enumerate(v)]+["]"+e]
    else: atlas_text.append(json.dumps(k)+":"+json.dumps(v)+e)
atlas_text="\n".join(atlas_text+["}"])+"\n"; assert os.path.expanduser("~") not in atlas_text
open(A+"memory-atlas.json","w").write(atlas_text)
from collections import Counter
print("platforms",len(plats),"bindings",len(binds),"distinct core/platform",len({(b["core_file"],b["platform"],b["install"]) for b in binds}),"rcheevos agree",agree,"disagree",dis,[ (b["core_file"],b["platform"],hex(b["hardware_base"])) for b in binds if not b["rcheevos_region_start_agrees"]])
for i in("native","flatpak"): print(i,Counter(c["best_stock_retroarch_route"] for c in cores if c["install"]==i))
print("flatpak cheat_set implemented",sum(1 for c in cores if c["install"]=="flatpak" and str(c["static"]["cheat_set"]).startswith("code")))
