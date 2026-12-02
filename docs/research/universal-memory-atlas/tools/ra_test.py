#!/usr/bin/env python3
"""Stock RetroArch (distro) READ_CORE_RAM / WRITE_CORE_RAM / READ_CORE_MEMORY over stdin, calibration ROM, private sandbox.
Usage inside sandbox: ra_test.py CORE ROM OFFSET LAYOUT"""
import subprocess,sys,os,time,select,json
core,rom,off,lay,out=sys.argv[1:6]; off=int(off,0); f={"id":lambda i:i,"swap16":lambda i:i^1}[lay]; H=os.environ["HOME"]
xv=subprocess.Popen(["Xvfb",":78","-nolisten","tcp","-screen","0","640x480x24"],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL); time.sleep(1.5); os.environ["DISPLAY"]=":78"
ra=os.environ.get("RA","/usr/games/retroarch"); p=subprocess.Popen([ra,"-v","--config",H+"/ra.cfg","-L",core,rom],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=open(out+".log","wb"),bufsize=0)
fd=p.stdout.fileno(); raw=b""
def ask(c,pre,t=3):
    global raw
    p.stdin.write((c+"\n").encode()); end=time.time()+t; b=b""
    while time.time()<end:
        r,_,_=select.select([fd],[],[],max(0,end-time.time()))
        if r:
            x=os.read(fd,1<<20)
            if not x: return "DEAD"
            b+=x
            for l in b.split(b"\n")[:-1]:
                if l.startswith(pre): return l.decode(errors="replace")
    return None
def rd(a,n):
    l=ask(f"READ_CORE_RAM {a:x} {n}",b"READ_CORE_RAM")
    if not l or " -1" in l: return None
    return bytes(int(x,16) for x in l.split()[2:])
R={"core":os.path.basename(core),"rom":os.path.basename(rom)}; time.sleep(6)
try:
    R["status"]=ask("GET_STATUS",b"GET_STATUS"); R["core_memory"]=ask(f"READ_CORE_MEMORY {off:x} 4",b"READ_CORE_MEMORY"); b=rd(off,8); R["core_ram"]=b.hex() if b else None
    c0=rd(off+0x10,2); time.sleep(.3); c1=rd(off+0x10,2); R["counter_moves"]=c0!=c1
    t,g=f(off+0x20),f(off+0x21); R["flag_before"]=rd(g,1).hex(); p.stdin.write(f"WRITE_CORE_RAM {t:x} 5a\n".encode()); time.sleep(.5); R["flag_after"]=rd(g,1).hex()
    n=200; t0=time.time(); [rd(off,256) for _ in range(n)]; R["reads_per_s_256B"]=round(n/(time.time()-t0))
    t0=time.time(); z=rd(0,65536) if os.environ.get("BIG") else None; R["64k_read_s"]=round(time.time()-t0,3) if z else None
    ask("PAUSE_TOGGLE",b"#",.5); R["paused"]=ask("GET_STATUS",b"GET_STATUS"); a=rd(off+0x10,2); time.sleep(.4); R["paused_stable"]=a==rd(off+0x10,2); ask("FRAMEADVANCE",b"#",.5); R["after_frameadvance_moves"]=rd(off+0x10,2)!=a
except Exception as e: R["error"]=repr(e)
p.terminate()
try: p.wait(5)
except Exception: p.kill()
xv.terminate(); print(json.dumps(R))
