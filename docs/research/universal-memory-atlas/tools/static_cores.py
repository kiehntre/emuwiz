#!/usr/bin/env python3
"""Static facts about installed libretro cores, read from the ELF files only (nothing is executed)."""
import sys,os,json,struct,re,subprocess,hashlib
PAT=re.compile(rb"[\xb8-\xbb\xbd-\xbf]\x24\x00\x01\x00")           # mov r32,0x10024 = SET_MEMORY_MAPS|EXPERIMENTAL
ACH=re.compile(rb"[\xb8-\xbb\xbd-\xbf]\x2a\x00\x01\x00")           # SET_SUPPORT_ACHIEVEMENTS
def secs(f):
    h=f[:64]; shoff,=struct.unpack_from("<Q",h,40); es,n,si=struct.unpack_from("<HHH",h,58)
    S=[struct.unpack_from("<IIQQQQIIQQ",f,shoff+i*es) for i in range(n)]
    st=S[si]; name=lambda o:f[st[4]+o:f.index(b"\0",st[4]+o)].decode()
    return {name(s[0]):s for s in S}
def info(path,infodir):
    f=open(path,"rb").read(); b=os.path.basename(path)[:-len("_libretro.so")]; r={"core":b,"path":path,"size":len(f),"sha256":hashlib.sha256(f).hexdigest()}
    try:S=secs(f)
    except Exception as e: r["error"]=str(e); return r
    t=S.get(".text"); txt=f[t[4]:t[4]+t[5]] if t else b""
    r["set_memory_maps_sites"]=len(PAT.findall(txt)); r["set_support_achievements_sites"]=len(ACH.findall(txt))
    syms={}
    for l in subprocess.run(["nm","-D","-S","--defined-only",path],capture_output=True,text=True).stdout.splitlines():
        p=l.split()
        if len(p)>=4 and p[3].startswith("retro_"): syms[p[3]]=(int(p[0],16),int(p[1],16))
    def body(n):
        if n not in syms: return None
        a,z=syms[n]; off=a-t[3]
        return txt[off:off+z] if 0<=off<len(txt) else b""
    def kind(n):
        x=body(n)
        if x is None: return "absent"
        x=x.lstrip(b"\xf3\x0f\x1e\xfa") if x.startswith(b"\xf3\x0f\x1e\xfa") else x
        if x[:1]==b"\xc3": return "empty"
        if x[:3] in(b"\x31\xc0\xc3",b"\x33\xc0\xc3"): return "returns_zero"
        return "code:%d"%len(x)
    for n in("retro_get_memory_data","retro_get_memory_size","retro_cheat_set","retro_cheat_reset","retro_serialize","retro_serialize_size"): r[n]=kind(n)
    r["hc_set_debugger"]=b"hc_set_debug" in f
    r["gdb_stub_strings"]=bool(re.search(rb"qSupported|vCont\?|qXfer:features",f))
    i=os.path.join(infodir,b+"_libretro.info")
    if os.path.exists(i):
        d=dict(re.findall(r'^(\w+)\s*=\s*"?(.*?)"?\s*$',open(i,errors="replace").read(),re.M))
        r["info"]={k:d.get(k) for k in("corename","systemname","systemid","license","display_version","supported_extensions","cheats","memory_descriptors","libretro_saves","savestate_features","needs_fullpath","supports_no_game","is_experimental")}
    return r
from concurrent.futures import ThreadPoolExecutor
d,i,out=sys.argv[1:4]
P=sorted(os.path.join(d,x) for x in os.listdir(d) if x.endswith("_libretro.so"))
with ThreadPoolExecutor(4) as e: R=list(e.map(lambda p:info(p,i),P))
json.dump(R,open(out,"w"),indent=1)
n=lambda k,v:sum(1 for r in R if r.get(k)==v)
print(len(R),"cores; SET_MEMORY_MAPS in binary:",sum(1 for r in R if r.get("set_memory_maps_sites")),"; get_memory_data code:",sum(1 for r in R if str(r.get("retro_get_memory_data")).startswith("code")),"zero:",n("retro_get_memory_data","returns_zero"),"; cheat_set code:",sum(1 for r in R if str(r.get("retro_cheat_set")).startswith("code")),"; hc debugger:",[r["core"] for r in R if r.get("hc_set_debugger")],"gdb:",[r["core"] for r in R if r.get("gdb_stub_strings")])
