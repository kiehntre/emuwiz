#!/usr/bin/env python3
"""EmuWiz platform list and launch map (parsed from source) against installed cores and libretro-core-info. Core hints only: a hint is not a capability."""
import re,json,os,sys
A=os.path.join(os.path.dirname(os.path.abspath(__file__)),"../atlas/"); R=os.path.join(A,"../../../../crates/archivefs-core/src/"); info=sys.argv[1]
plats=re.findall(r'^        id: "([^"]+)",',open(R+"platform/mod.rs").read().split("pub const PLATFORMS")[1],re.M)
L={p:(re.findall(r'"([^"]+)"',s),re.findall(r'"([^"]+)"',h)) for p,s,h in re.findall(r'platform_id: "([^"]+)",\s*standalone_adapters: &\[(.*?)\],.*?retroarch_core_hints: &\[(.*?)\]',open(R+"launch/platform_map.rs").read(),re.S)}
a=json.load(open(A+"memory-atlas.json")); cr={(c["install"],c["core_file"]):c["best_stock_retroarch_route"] for c in a["cores"]}; ver={(b["install"],b["core_file"],b["platform"]) for b in a["bindings"]}; KEY={"Atari2600":"A2600","Game Boy":"GB","Game Boy Advance":"GBA","Game Boy Color":"GBC","GameGear":"GG","MasterSystem":"SMS","MegaDrive":"MD","NES":"NES","PSX":"PS1","SNES":"SNES","TurboGrafx-16":"PCE","PC Engine":"PCE"}
up={f[:-14] for f in os.listdir(info) if f.endswith("_libretro.info")}; inst={i:{c for j,c in cr if j==i} for i in("native","flatpak")}
rows=[]
for p in sorted(set(plats)|set(L)):
    s,h=L.get(p,([],[])); rows.append({"emuwiz_platform":p,"in_platform_list":p in plats,"standalone_adapters":s,"core_hints":[{"core":c,"native_route":cr.get(("native",c),"not installed"),"flatpak_route":cr.get(("flatpak",c),"not installed"),"calibration_verified":sorted(i for i in("native","flatpak") if (i,c,KEY.get(p)) in ver)} for c in h]})
out={"platforms":rows,"upstream_info_files":len(up),"not_installed_anywhere":sorted(up-inst["native"]-inst["flatpak"]),"installed_without_upstream_info":sorted((inst["native"]|inst["flatpak"])-up)}
json.dump(out,open(A+"emuwiz-comparison.json","w"),indent=1)
md=["# EmuWiz platforms against installed cores (generated)","","Core hints come from EmuWiz's launch map. `exposes` is a stock RetroArch route seen in the sweep, not a Cheat Finder capability. `calibrated` means a calibration ROM for that exact platform passed. No real game was tested.","","| EmuWiz platform | Core hint | Native | Flatpak | Calibrated | Standalone adapters |","|---|---|---|---|---|---|"]
for r in rows:
    for x in r["core_hints"] or [{"core":"-","native_route":"-","flatpak_route":"-","calibration_verified":[]}]: md.append(f"| {r['emuwiz_platform']} | {x['core']} | {x['native_route']} | {x['flatpak_route']} | {', '.join(x['calibration_verified']) or 'no'} | {', '.join(r['standalone_adapters']) or '-'} |")
open(A+"../EMUWIZ-COMPARISON.md","w").write("\n".join(md)+"\n")
hp=[r for r in rows if r["core_hints"]]; live=[r for r in hp if any(x["native_route"] in("core_ram","core_memory") or x["flatpak_route"] in("core_ram","core_memory") for x in r["core_hints"])]; cal=[r for r in hp if any(x["calibration_verified"] for x in r["core_hints"])]
print(len(rows),"platforms;",len(L),"in launch map;",len(hp),"with core hints;",len(live),"with a hinted core that exposed memory:",[r["emuwiz_platform"] for r in live],"; calibrated:",[r["emuwiz_platform"] for r in cal]); print(len(up),"upstream info files;",len(out["not_installed_anywhere"]),"not installed in either set")
