"""One abstraction over very different emulators. A backend offers: name, caps, rd(hw,n), wr(hw,bytes), step(n), freeze(hw,b)/thaw.
Addresses are ORIGINAL HARDWARE addresses; each backend translates through a verified binding (space, base, layout)."""
import socket,subprocess,time,os,json,struct
F={"id":lambda i:i,"swap16":lambda i:i^1,"swap32":lambda i:i^3}
class Bound:                                        # any text-protocol transport + one verified binding
    def __init__(s,q,space,base,layout,hw0,size,caps): s.q,s.sp,s.base,s.f,s.l,s.hw0,s.size,s.caps=q,space,base,F[layout],layout,hw0,size,caps
    def off(s,hw): o=hw-s.hw0; assert 0<=o<s.size,"outside verified region"; return o+s.base
    def rd(s,hw,n):
        o=s.off(hw); assert o+n<=s.base+s.size; a=o&~3; m=((o+n+3)&~3)-a; b=b""
        while len(b)<m:
            k=min(4096,m-len(b)); b+=bytes.fromhex(s.q(f"read {s.sp} {a+len(b):x} {k}")["hex"])
        return bytes(b[s.f(o+i)-a] for i in range(n))
    def wr(s,hw,d):
        for i,x in enumerate(d): assert s.q(f"write {s.sp} {s.f(s.off(hw+i)):x} {x:02x}")["ok"]
    def step(s,n): s.q(f"frames {n}")
    def freeze(s,hw,x):
        if "freeze" in s.caps: s.q(f"freeze {s.sp} {s.f(s.off(hw)):x} {x:02x}"); return True
        return False
    def thaw(s): s.q("thaw")
class GdbRsp:
    """Minimal GDB remote serial protocol client (mGBA; the same protocol is in melonDS, Azahar, RPCS3, xemu, Cemu, Vita3K, DuckStation...)."""
    caps={"read","write","halt","step","breakpoint","watchpoint"}
    def __init__(s,port):
        for _ in range(60):
            try: s.s=socket.create_connection(("127.0.0.1",port),2); break
            except OSError: time.sleep(.3)
        s.s.settimeout(8); s.b=b""; s.x("qSupported:swbreak+"); s.halt=s.x("?")
    def send(s,c): s.s.sendall(b"$"+c.encode()+b"#%02x"%(sum(c.encode())&255))
    def recv(s):
        while 1:
            i=s.b.find(b"$")
            j=s.b.find(b"#",i) if i>=0 else -1
            if j>=0 and len(s.b)>=j+3: r=s.b[i+1:j].decode(); s.b=s.b[j+3:]; s.s.sendall(b"+"); return r
            d=s.s.recv(65536)
            if not d: raise EOFError
            s.b+=d
    def x(s,c): s.send(c); return s.recv()
    def rd(s,hw,n):
        b=b""
        while len(b)<n: k=min(256,n-len(b)); b+=bytes.fromhex(s.x(f"m{hw+len(b):x},{k:x}"))
        return b
    def wr(s,hw,d): assert s.x(f"M{hw:x},{len(d):x}:{d.hex()}")=="OK"
    def step(s,n): s.send("c"); time.sleep(.02*n+.4); s.s.sendall(b"\x03"); s.recv()
    def freeze(s,*a): return False
    def watch(s,hw,n,kind=2): r=s.x(f"Z{kind},{hw:x},{n:x}"); s.send("c"); t=s.recv(); s.x(f"z{kind},{hw:x},{n:x}"); pc=None; g=s.x("g"); return r,t,struct.unpack_from("<I",bytes.fromhex(g),15*4)[0]
def scan(b,base,n,steps=4):
    """Generic unknown-initial differential search for a little/any-endian u16 that changes every time; then a noise filter."""
    prev=b.rd(base,n); c=set(range(n-1))
    for _ in range(steps):
        b.step(2); cur=b.rd(base,n); c={i for i in c if cur[i:i+2]!=prev[i:i+2]}; prev=cur
    return c
def run(b,hw,order,label):
    nat=bytes.fromhex("EFBEADDE04030201" if order=="le32" else "DEADBEEF01020304"); R={"backend":label}
    b.step(400); R["pattern_at_hw_address"]=b.rd(hw,8)==nat
    base=max(getattr(b,"hw0",0),hw&~0xff); n=min(0x200,getattr(b,"hw0",base)+getattr(b,"size",0x200)-base)
    c=scan(b,base,n); R["u16_counter_found"]=any(base+i in (hw+0x10,hw+0xf,hw+0x11) for i in c); R["candidates"]=len(c)
    b.wr(hw+0x20,b"\x5a"); b.step(6); R["write_seen_by_game"]=b.rd(hw+0x21,1)==b"\x01"; b.wr(hw+0x20,b"\0"); b.wr(hw+0x21,b"\0"); b.step(2)
    if b.freeze(hw+0x20,0x5a): b.step(5); b.wr(hw+0x20,b"\0"); b.step(5); R["freeze"]=b.rd(hw+0x20,1)==b"\x5a"; b.thaw()
    return R
