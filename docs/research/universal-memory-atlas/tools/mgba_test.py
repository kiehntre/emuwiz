import sys,os,subprocess,json; sys.path.insert(0,"/tmp/poc"); from universal import *
import time; xv=subprocess.Popen(["Xvfb",":80","-nolisten","tcp","-screen","0","640x480x24"],stdout=subprocess.DEVNULL,stderr=subprocess.DEVNULL); time.sleep(1.5); os.environ.update(DISPLAY=":80",QT_QPA_PLATFORM="xcb",LIBGL_ALWAYS_SOFTWARE="1",__GLX_VENDOR_LIBRARY_NAME="mesa"); exe=sys.argv[1]
os.environ["QT_PLUGIN_PATH"]=os.path.join(os.path.dirname(exe),"../plugins"); os.environ["SDL_AUDIODRIVER"]="dummy"
p=subprocess.Popen([exe,"-g","/tmp/roms/cal.gba"],stdout=open("/tmp/h/g.log","wb"),stderr=subprocess.STDOUT)
try:
    b=GdbRsp(2345); R=run(b,0x03000100,"le32","mGBA GDB"); R["hit_by_write_watch"]=b.watch(0x03000110,2)
except Exception as e: R={"backend":"mGBA GDB","error":repr(e),"log":open("/tmp/h/g.log",errors="replace").read()[-600:]}
p.kill(); p.wait(); xv.kill(); print(json.dumps(R))
