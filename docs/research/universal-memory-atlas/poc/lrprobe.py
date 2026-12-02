"""Drives lrhost inside a sandbox: no network, /dev/input hidden, scratch HOME, read-only root."""
import subprocess,json,os,select,time
SC=os.environ["EX4_SCRATCH"]; ORD={"id":lambda i:i,"swap16":lambda i:i^1,"swap32":lambda i:i^3}
class Host:
    def __init__(s,core,rom="-",opts=(),timeout=25,extra_ro=()):
        s.t=timeout; d=os.path.join(SC,"sys",os.path.basename(core)+str(os.getpid())+str(time.monotonic_ns())); os.makedirs(d); s.err=open(os.path.join(d,"stderr.log"),"wb"); s.dir=d
        s.p=subprocess.Popen(["timeout","-k","2","120","prlimit","--as=8589934592","--core=0","bwrap","--ro-bind","/","/","--dev","/dev","--proc","/proc","--tmpfs","/tmp","--tmpfs","/run","--tmpfs","/mnt","--ro-bind",SC+"/lrhost","/tmp/lrhost","--ro-bind",SC+"/roms","/tmp/roms","--bind",d,"/tmp/d","--unshare-net","--unshare-pid","--unshare-ipc","--die-with-parent","--new-session","--clearenv","--setenv","HOME","/tmp/d","--setenv","PATH","/usr/bin",*extra_ro,"/tmp/lrhost",core,"/tmp/d",rom,*opts],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=s.err)
        s.buf=b""; s.log=[]
    def line(s,t=None):
        end=time.time()+(t or s.t)
        while b"\n" not in s.buf:
            r,_,_=select.select([s.p.stdout],[],[],max(0,end-time.time()))
            if not r: raise TimeoutError
            b=os.read(s.p.stdout.fileno(),1<<20)
            if not b: raise EOFError("exit %s"%s.p.wait())
            s.buf+=b
        l,s.buf=s.buf.split(b"\n",1); return json.loads(l)
    def start(s):
        while 1:
            r=s.line(); s.log.append(r)
            if not r["ok"] or r["stage"]=="load": return r
    def cmd(s,c): s.p.stdin.write(c.encode()+b"\n"); s.p.stdin.flush(); return s.line()
    def read(s,sp,a,n):
        r=s.cmd(f"read {sp} {a:x} {n}"); return bytes.fromhex(r["hex"]) if r["ok"] else None
    def write(s,sp,a,b): return s.cmd(f"write {sp} {a:x} {b.hex()}")["ok"]
    def close(s):
        try: s.p.stdin.write(b"quit\n"); s.p.stdin.flush()
        except Exception: pass
        try: s.p.wait(3)
        except Exception: s.p.kill(); s.p.wait()
        s.err.close()
def dump(h,sp,n):
    b=b""
    while len(b)<n:
        x=h.read(sp,len(b),min(1<<20,n-len(b)))
        if x is None: break
        b+=x
    return b
def perm(b,l):
    if l=="id": return b
    k=2 if l=="swap16" else 4; n=len(b)//k*k; return b"".join(b[i:i+k][::-1] for i in range(0,n,k))
def calibrate(h,meta,frames=400,cap=1<<25):
    """Finds the calibration pattern in everything the core exposes; returns verified mappings."""
    h.cmd(f"frames {frames}"); R=h.cmd("regions"); pat=bytes.fromhex("DEADBEEF01020304"); nat=pat if meta["order"]!="le32" else bytes.fromhex("EFBEADDE04030201"); out=[]
    sp=[(f"r{i['id']}",i["size"]) for i in R["ids"] if i["data"] and i["size"]]+[(f"m{d['i']}",d["len"]) for d in R["map"] if d["ptr"]]
    for s,z in sp:
        if z>cap: continue
        b=dump(h,s,z)
        for l in("id","swap16","swap32"):
            q=perm(b,l); i=q.find(nat)
            if i<0: continue
            f=ORD[l]; rd=lambda o:h.read(s,f(i+o),1)[0]
            c0=rd(0x10)|rd(0x11)<<8; h.cmd("frames 3"); c1=rd(0x10)|rd(0x11)<<8; f0=rd(0x21); h.write(s,f(i+0x20),b"\x5a"); h.cmd("frames 5"); f1=rd(0x21)
            h.write(s,f(i+0x20),b"\0"); h.write(s,f(i+0x21),b"\0"); h.cmd("frames 2"); back=rd(0x21)
            out.append({"space":s,"size":z,"offset":i,"layout":l,"counter_moves":c0!=c1,"write_seen_by_game":f0==0 and f1==1,"restored":back==0,"start":next((d["start"] for d in R["map"] if f"m{d['i']}"==s),None)}); break
    return R,out
