import sys,os,json; sys.path.insert(0,os.path.join(os.path.dirname(os.path.abspath(__file__)),"../poc")); from lrprobe import *
D=sys.argv[1]; out=sys.argv[2]; only=sys.argv[3:]; Rm=json.load(open(SC+"/roms/roms.json"))
T={"cal.gb":["gambatte","mgba","sameboy","gearboy","tgbdual","DoubleCherryGB","vbam","fixgb","skyemu"],"cal.gbc":["gambatte","mgba","sameboy","gearboy","vbam"],"cal.gba":["mgba","gpsp","vbam","vba_next","mednafen_gba","meteor","skyemu","noods"],"cal.sfc":["snes9x","snes9x2010","snes9x2005","snes9x2002","bsnes","bsnes-jg","bsnes_mercury_balanced","bsnes2014_balanced","mesen-s","mednafen_supafaust","mednafen_snes"],"cal.md":["genesis_plus_gx","genesis_plus_gx_wide","picodrive","blastem","clownmdemu"],"cal.sms":["genesis_plus_gx","picodrive","gearsystem","smsplus"],"cal.gg":["genesis_plus_gx","gearsystem","smsplus"],"cal.nes":["mesen","nestopia","fceumm","quicknes","fixnes"],"cal.pce":["mednafen_pce","mednafen_pce_fast","mednafen_supergrafx","geargrafx"],"cal.a26":["stella","stella2014","stella2023"],"cal.exe":["pcsx_rearmed","mednafen_psx","swanstation"],"cal.z64":["mupen64plus_next","parallel_n64"]}
O={"mupen64plus_next":["mupen64plus-rdp-plugin=angrylion","mupen64plus-rsp-plugin=parallel"],"parallel_n64":["parallel-n64-gfxplugin=angrylion"]}
res=[]
for rom,cs in T.items():
    for c in cs:
        if only and c not in only: continue
        p=f"{D}/{c}_libretro.so"
        if not os.path.exists(p): continue
        real=os.path.basename(os.path.realpath(p)); r={"rom":rom,"system":Rm[rom]["sys"],"core":c,"real_file":real,"hw_addr":Rm[rom]["addr"]}
        h=Host(p,"/tmp/roms/"+rom,O.get(c,[]))
        try:
            l=h.start(); r["name"]=h.log[0].get("name"); r["version"]=h.log[0].get("version"); r["load"]=l
            if l["ok"]: r["regions"],r["found"]=calibrate(h,Rm[rom])
        except Exception as e: r["error"]=f"{type(e).__name__} {e}"
        h.close(); res.append(r); print(rom,c,"" if real.startswith(c) else "->"+real,r.get("version"),r.get("error") or ("LOADFAIL" if not r["load"]["ok"] else [(f["space"],hex(f["offset"]),f["layout"],f["counter_moves"],f["write_seen_by_game"]) for f in r["found"]]),"maps",len((r.get("regions")or{}).get("map",[])),flush=True)
json.dump(res,open(out,"w"),indent=1)
