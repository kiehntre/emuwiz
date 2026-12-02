import sys,os,subprocess,socket,json,time; sys.path.insert(0,"/tmp/poc"); from universal import *
sysn,opt,rom,hw,order,ram0,size=sys.argv[1:8]; hw=int(hw,0); l=socket.socket(); l.bind(("127.0.0.1",0)); l.listen(1); os.environ["EX4_PORT"]=str(l.getsockname()[1])
p=subprocess.Popen(["/usr/games/mame",sysn,"-"+opt,rom,"-video","none","-sound","none","-nothrottle","-skip_gameinfo","-autoboot_script","/tmp/poc/mame_bridge.lua","-autoboot_delay","0","-cfg_directory","/tmp/h/cfg","-nvram_directory","/tmp/h/nv","-rompath","/tmp/h","-homepath","/tmp/h"],stdout=open("/tmp/h/m.log","wb"),stderr=subprocess.STDOUT,cwd="/tmp/h")
l.settimeout(25)
try:
    s,_=l.accept(); s.settimeout(20); f=s.makefile("rwb",buffering=0); rf=s.makefile("rb")
    def q(c): s.sendall(c.encode()+b"\n"); return json.loads(rf.readline())
    i=q("info"); b=Bound(q,"bus",int(ram0,0),"id",int(ram0,0),int(size,0),{"read","write","freeze","frames","pc"}); R=run(b,hw,order,"MAME Lua "+sysn); R["info"]=i; R["pc"]=q("pc")["pc"]
except Exception as e: R={"backend":"MAME "+sysn,"error":repr(e),"log":open("/tmp/h/m.log",errors="replace").read()[-400:]}
p.kill(); p.wait(); print(json.dumps(R))
