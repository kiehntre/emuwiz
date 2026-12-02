#!/usr/bin/env python3
"""Inside the sandbox: stock RetroArch + proxy core. Same client code for every system."""
import subprocess,sys,os,time,json,socket,select
core,rom,hw,space,off,lay,out=sys.argv[1:8]; hw=int(hw,0); off=int(off,0); f={"id":lambda i:i,"swap16":lambda i:i^1}[lay]; H=os.environ["HOME"]
xv=subprocess.Popen(["Xvfb",":79","-nolisten","tcp","-screen","0","640x480x24"],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL); time.sleep(1.5); os.environ["DISPLAY"]=":79"; os.environ["EX4_SOCK"]=H+"/s"
p=subprocess.Popen([os.environ.get("RA","/usr/games/retroarch"),"-v","--config",H+"/ra.cfg","-L",core,rom],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=open(out+".log","wb"),bufsize=0)
R={"core":os.path.basename(core),"rom":os.path.basename(rom)}; time.sleep(6)
try:
    s=socket.socket(socket.AF_UNIX); s.connect(H+"/s"); F=s.makefile("rwb")
    def q(c): F.write(c.encode()+b"\n"); F.flush(); return json.loads(F.readline())
    rd=lambda a,n=1:bytes.fromhex(q(f"read {space} {a:x} {n}")["hex"])
    R["sock_mode"]=oct(os.stat(H+"/s").st_mode&0o777); r=q("regions"); R["core_map"]=r["core_map"]
    p.stdin.write(b"GET_STATUS\n"); p.stdin.write(f"READ_CORE_MEMORY {hw:x} 4\n".encode()); time.sleep(1); o=b""
    while select.select([p.stdout],[],[],.2)[0]: o+=os.read(p.stdout.fileno(),65536)
    R["ra"]=[l for l in o.decode(errors="replace").splitlines() if l.startswith(("GET_STATUS","READ_CORE"))]
    R["pattern"]=bytes(rd(f(off+i))[0] for i in range(8)).hex()
    cnt=lambda:rd(f(off+0x10))[0]|rd(f(off+0x11))[0]<<8
    h=q("hold")["frame"]; a=cnt(); time.sleep(.4); R["hold_stable"]=a==cnt(); n=q("frames 7")["frame"]; R["exact_step"]=n-h==7; R["step_moves"]=cnt()!=a; q("resume")
    q(f"write {space} {f(off+0x20):x} 5a"); q("frames 5"); R["write_seen_by_game"]=rd(f(off+0x21))[0]==1; q(f"write {space} {f(off+0x20):x} 00"); q(f"write {space} {f(off+0x21):x} 00"); q("frames 3")
    q(f"freeze {space} {f(off+0x10):x} 77"); v=[]
    for _ in range(20): q("frames 1"); q("hold"); v.append(rd(f(off+0x10))[0]); q("resume")
    R["freeze_held_at_frame_end"]=all(x==0x77 for x in v); q("thaw")
    q(f"freeze {space} {f(off+0x20):x} 5a if {space} {f(off+0x21):x} > 05"); q("frames 5"); c0=rd(f(off+0x20))[0]; q(f"write {space} {f(off+0x21):x} 09"); q("frames 3"); R["conditional"]=(c0==0 and rd(f(off+0x20))[0]==0x5a); q("thaw")
    t=time.time(); k=300; [rd(0,256) for _ in range(k)]; R["reads_per_s_256B"]=round(k/(time.time()-t)); z=next(i["size"] for i in r["ids"] if i["id"]==2) if space=="r2" else 4096; t=time.time(); rd(0,z); R["full_region"]=[z,round(time.time()-t,4)]
except Exception as e: R["error"]=repr(e); R["log"]=open(out+".log",errors="replace").read()[-500:]
p.terminate()
try:p.wait(5)
except Exception:p.kill()
R["rc"]=p.poll(); xv.terminate(); print(json.dumps(R))
