#!/usr/bin/env python3
"""Static interface fingerprints of installed standalone emulators (nothing executed). AppImages: squashfs payload unpacked to scratch."""
import os,sys,re,json,struct,subprocess,hashlib,glob
S=sys.argv[1]; out=sys.argv[2]; H=os.path.expanduser("~")
FP=glob.glob("/var/lib/flatpak/app")+glob.glob(H+"/.local/share/flatpak/app")
def fp(app,pat): return next((x for b in FP for x in glob.glob(f"{b}/{app}/current/active/files/{pat}")),None)
A=H+"/Applications/"
T={"mGBA":[A+"mGBA/mGBA.AppImage"],"melonDS":[A+"melonDS/melonDS-x86_64.AppImage",A+"melonDS/melonDS"],"Dolphin":[A+"Dolphin/Dolphin.AppImage",A+"Dolphin/Dolphin_Emulator-2606a-anylinux-x86_64.AppImage"],"Cemu":glob.glob(A+"Cemu/Cemu-*.AppImage")+[A+"Cemu/Cemu.AppImage"],"Vita3K":[A+"Vita3K.AppImage"],"DuckStation":[A+"DuckStation/DuckStation.AppImage"],"PCSX2":[fp("net.pcsx2.PCSX2","bin/pcsx2-qt"),A+"PCSX2/PCSX2.AppImage"],"RPCS3":[fp("net.rpcs3.RPCS3","bin/rpcs3")],"PPSSPP":[fp("org.ppsspp.PPSSPP","bin/PPSSPPSDL"),A+"PPSSPP/PPSSPP.AppImage"],"xemu":[fp("app.xemu.xemu","bin/xemu"),A+"xemu.AppImage"],"Ryujinx":[fp("io.github.ryubing.Ryujinx","bin/Ryujinx"),fp("io.github.ryubing.Ryujinx","bin/Ryujinx.dll")],"Azahar":[fp("org.azahar_emu.Azahar","bin/azahar"),A+"Azahar/Azahar.AppImage"],"Flycast":[A+"Flycast/flycast-x86_64-2.7.AppImage"],"Eden":[A+"Eden.AppImage"],"shadPS4":[H+"/.local/share/shadPS4QtLauncher/versions/Pre-release/Shadps4-sdl.AppImage"],"Xenia":[A+"Xenia.AppImage"],"MAME":["/usr/games/mame"],"VICE":["/usr/bin/x64sc"],"FS-UAE":["/usr/bin/fs-uae"],"Hatari":["/usr/bin/hatari"],"ScummVM":["/usr/games/scummvm"],"DOSBox":["/usr/bin/dosbox"],"Caprice32":[H+"/.local/bin/caprice32"],"RetroArch-native":["/usr/games/retroarch"],"RetroArch-flatpak":[fp("org.libretro.RetroArch","bin/retroarch")]}
SIG={"gdb_rsp":rb"qSupported|qXfer:features|vCont\?","gdb_words":rb"(?i)gdb ?(stub|server|port)","pine":rb"(?i)\bpine\b.{0,24}(socket|server|slot|ipc)|PINEServer|\.sock\.%|pcsx2\.sock|rpcs3\.sock|duckstation\.sock","lua":rb"Lua 5\.\d|luaL_","websocket_debugger":rb"memory\.read_u8|cpu\.breakpoint\.add|debugger\.ppsspp","qmp":rb"human-monitor-command|\"QMP\"|qmp_capabilities","vice_binmon":rb"binarymonitor","mem_shm":rb"dolphin-emu\.%|/dev/shm|shm_open|memfd_create","rcheevos":rb"rc_client_|RetroAchievements","cheat_engine":rb"(?i)action ?replay|gameshark|ar codes?|cheat","rpc_udp_45987":rb"45987|RPCServer|rpc/server|RPC::","memory_viewer":rb"(?i)memory (viewer|view|editor)","breakpoint":rb"(?i)breakpoint|watchpoint","scripting_py":rb"Py_Initialize","read_core_ram":rb"READ_CORE_RAM"}
def unpack(p):
    f=open(p,"rb"); e=f.read(64); off,=struct.unpack_from("<Q",e,40); es,n=struct.unpack_from("<HH",e,58); o=off+es*n; f.seek(o); m=f.read(8)
    d=f"{S}/app/{hashlib.md5(p.encode()).hexdigest()[:8]}"
    if m[:4]==b"hsqs":
        if not os.path.isdir(d): os.makedirs(S+"/app",exist_ok=True); subprocess.run(["unsquashfs","-q","-n","-o",str(o),"-d",d,p],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL)
        return d,None
    return None,m.hex()
R=[]
for n,ps in T.items():
    for p in [x for x in ps if x and os.path.isfile(x)]:
        p0=os.path.realpath(p); r={"emulator":n,"path":p,"real":p0,"size":os.path.getsize(p0)}; b=open(p0,"rb").read(64)
        files=[p0]
        if b[8:11]==b"AI\x02" or p.endswith(".AppImage"):
            d,m=unpack(p0)
            if not d: r["note"]="payload not squashfs ("+str(m)+"), scanned as a compressed whole"
            else:
                fs=[os.path.join(a,x) for a,_,c in os.walk(d) for x in c]; fs=[x for x in fs if os.path.isfile(x) and not os.path.islink(x) and open(x,"rb").read(4)==b"\x7fELF"]; files=sorted(fs,key=os.path.getsize,reverse=True); key=n.lower()[:5]; files=[x for x in files if key in os.path.basename(x).lower()] or files[:1]; r["payload"]=[os.path.relpath(x,d) for x in files]
        data=b"".join(open(x,"rb").read() for x in files); r["sha256"]=hashlib.sha256(data).hexdigest()[:16]
        r["signals"]={k:len(re.findall(v,data)) for k,v in SIG.items() if re.search(v,data)}; R.append(r); print(n,os.path.basename(p),r.get("payload",""),r["signals"],r.get("note",""),flush=True)
json.dump(R,open(out,"w"),indent=1)
