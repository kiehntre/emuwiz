#!/usr/bin/env python3
"""Self-made calibration ROMs (no third-party code). Every ROM: writes the 8-byte pattern at P, counts a 16-bit value at P+0x10,
and, when it sees 0x5A at P+0x20, sets P+0x21 = 1. That last step proves that a write from outside reached the emulated CPU."""
import sys,os,struct,json
out=sys.argv[1]; os.makedirs(out,exist_ok=True); PAT=bytes.fromhex("DEADBEEF01020304"); H={}
def put(n,d,**k): open(os.path.join(out,n),"wb").write(d); H[n]=k
hx=bytes.fromhex
def gb(color):
    r=bytearray(b"\0"*0x8000); r[0x100:0x104]=hx("00C35001"); r[0x134:0x13C]=b"EMUWZCAL"; r[0x143]=0x80 if color else 0
    c=hx("F331FEDF AFEA20C1EA21C1EA10C1EA11C1 2100C1")+b"".join(bytes([0x3E,b,0x22]) for b in PAT)
    loop=hx("2110C134200223 34 FA20C1FE5A20053E01EA21C1 060005 20FD"); c+=loop; c+=bytes([0x18,(256-len(loop)-2)&255]); r[0x150:0x150+len(c)]=c
    x=0
    for i in range(0x134,0x14D): x=(x-r[i]-1)&255
    r[0x14D]=x; s=sum(r)&0xffff; r[0x14E:0x150]=struct.pack(">H",s); return bytes(r)
def c6502(page,org,pre=b""):
    c=hx("78D8A2FF9A")+pre
    for o in(0x20,0x21,0x10,0x11): c+=hx("A900")+bytes([0x8D,o,page])
    for i,b in enumerate(PAT): c+=bytes([0xA9,b,0x8D,i,page])
    L=org+len(c); c+=bytes([0xEE,0x10,page,0xD0,3,0xEE,0x11,page,0xAD,0x20,page,0xC9,0x5A,0xD0,5,0xA9,1,0x8D,0x21,page,0xA0,0,0x88,0xD0,0xFD,0x4C])+struct.pack("<H",L); return c
put("cal.gb",gb(0),sys="GB",addr=0xC100,order="le"); put("cal.gbc",gb(1),sys="GBC",addr=0xC100,order="le")
p=bytearray(b"\xff"*0x8000); c=c6502(2,0x8000); p[:len(c)]=c; p[0x7FFA:]=struct.pack("<HHH",0x8000,0x8000,0x8000)
put("cal.nes",b"NES\x1a"+bytes([2,1,0,0])+b"\0"*8+bytes(p)+b"\0"*8192,sys="NES",addr=0x200,order="le")
p=bytearray(b"\xff"*0x8000); c=c6502(2,0x8000); p[:len(c)]=c; p[0x7FC0:0x7FE0]=b"EMUWIZ CALIBRATION   "+bytes([0x20,0,5,0,1,0,0,0,0,0,0]); p[0x7FFC:0x7FFE]=struct.pack("<H",0x8000); p[0x7FFA:0x7FFC]=struct.pack("<H",0x8000)
p[0x7FDC:0x7FE0]=b"\xff\xff\0\0"; s=sum(p)&0xffff; p[0x7FDC:0x7FE0]=struct.pack("<HH",s^0xffff,s); put("cal.sfc",bytes(p),sys="SNES",addr=0x7E0200,order="le")
p=bytearray(b"\xff"*0x8000); c=c6502(0x22,0xE000,hx("A9F85302")); p[:len(c)]=c; p[0x1FF6:0x2000]=struct.pack("<H",0xE000)*5; put("cal.pce",bytes(p),sys="PCE",addr=0x1F0200,order="le")
p=bytearray(b"\xff"*0x1000); c=hx("78D8A2FF9A")
for o in(0xA0,0xA1,0x90,0x91): c+=bytes([0xA9,0,0x85,o])
for i,b in enumerate(PAT): c+=bytes([0xA9,b,0x85,0x80+i])
L=0xF000+len(c); c+=hx("E690D002E691A5A0C95AD004A90185A1A0008 8D0FD4C".replace(" ",""))+struct.pack("<H",L); p[:len(c)]=c; p[0xFFA:]=struct.pack("<HHH",0xF000,0xF000,0xF000); put("cal.a26",bytes(p),sys="A2600",addr=0x80,order="le")
z=hx("F331F0DFAF3220C13221C13210C13211C12100C1")+b"".join(bytes([0x36,b,0x23]) for b in PAT); loop=hx("2110C1342002 2334 3A20C1FE5A20053E013221C1060010FE"); z+=loop+bytes([0x18,(256-len(loop)-2)&255])
for e,sy,cc in(("sms","SMS",0x40),("gg","GG",0x60)):
    p=bytearray(b"\0"*0x8000); p[:len(z)]=z; p[0x7FF0:0x7FF8]=b"TMR SEGA"; p[0x7FFF]=cc|0xC; put("cal."+e,bytes(p),sys=sy,addr=0xC100,order="le")
m=hx("46FC270023FC5345474100A1400023FCDEADBEEF00FF010023FC0102030400FF010442B900FF012042B900FF0110"); loop=hx("527900FF01100C39005A00FF0120660813FC000100FF0121303C010051C8FFFE"); m+=loop+bytes([0x60,(256-len(loop)-2)&255])
p=bytearray(b"\0"*0x20000); p[:8]=struct.pack(">II",0xFFE000,0x200)
for i in range(2,64): p[i*4:i*4+4]=struct.pack(">I",0x200)
p[0x100:0x110]=b"SEGA MEGA DRIVE "; p[0x120:0x150]=b"EMUWIZ CALIBRATION".ljust(48); p[0x150:0x180]=b"EMUWIZ CALIBRATION".ljust(48); p[0x180:0x18E]=b"GM 00000000-00"; p[0x1A0:0x1B0]=struct.pack(">IIII",0,0x1FFFF,0xFF0000,0xFFFFFF); p[0x1F0:0x1F3]=b"JUE"; p[0x200:0x200+len(m)]=m
put("cal.md",bytes(p),sys="MD",addr=0xFF0100,order="be")
w=[0xE3A00403,0xE2800C01,0,0,0,0,0xE3A04402,0xE2844C01,0,0,0xE3A02000,0xE5802020,0xE5802010]
lit=len(w)+12 # literal index
w[2]=0xE59F1000|((lit-2-2)*4); w[3]=0xE5801000; w[4]=0xE59F1000|((lit+1-4-2)*4); w[5]=0xE5801004; w[8]=0xE59F1000|((lit+2-8-2)*4); w[9]=0xE5841000
ls=len(w); w+=[0xE1D011B0,0xE2811001,0xE1C011B0,0xE5D01020,0xE351005A,0x03A01001,0x05C01021,0xE3A03C01,0xE2533001,0x1AFFFFFD]; w.append(0xEA000000|((ls-len(w)-2)&0xffffff)); w.append(0xE1A00000); assert len(w)==lit; w+=[0xDEADBEEF,0x01020304,0xCAFEF00D]
p=bytearray(b"\0"*0x10000); p[:4]=struct.pack("<I",0xEA00002E); p[0xA0:0xAC]=b"EMUWIZCALIB\0"; p[0xAC:0xB0]=b"EWCE"; p[0xB0:0xB2]=b"00"; p[0xB2]=0x96; x=0
for i in range(0xA0,0xBD): x=(x-p[i])&255
p[0xBD]=(x-0x19)&255; p[0xC0:0xC0+4*len(w)]=struct.pack("<%dI"%len(w),*w); put("cal.gba",bytes(p),sys="GBA",addr=0x03000100,order="le32")
def mips(base):
    i=lambda op,s,t,im:(op<<26)|(s<<21)|(t<<16)|(im&0xffff)
    c=[i(15,0,8,base>>16),i(15,0,9,0xDEAD),i(13,9,9,0xBEEF),i(43,8,9,0x100),i(15,0,9,0x0102),i(13,9,9,0x0304),i(43,8,9,0x104),i(43,8,0,0x110),i(43,8,0,0x120)]
    L=len(c); c+=[i(37,8,10,0x110),0,i(9,10,10,1),i(41,8,10,0x110),i(36,8,11,0x120),i(9,0,12,0x5a),i(5,11,12,3),0,i(9,0,13,1),i(40,8,13,0x121),i(9,0,14,0x100),i(9,14,14,-1),i(5,14,0,-2),0]
    c.append(i(4,0,0,L-len(c)-1)); c.append(0); return c
c=mips(0x80100000); code=struct.pack("<%dI"%len(c),*c).ljust(2048,b"\0"); hd=bytearray(2048); hd[:8]=b"PS-X EXE"; struct.pack_into("<IIII",hd,0x10,0x80010000,0,0x80010000,2048); struct.pack_into("<II",hd,0x30,0x801FFFF0,0); put("cal.exe",bytes(hd)+code,sys="PS1",addr=0x80100100,order="le32")
c=mips(0xA0100000); p=bytearray(b"\0"*0x101000); struct.pack_into(">IIII",p,0,0x80371240,0xF,0x80001000,0x1444); p[0x20:0x34]=b"EMUWIZ CALIBRATION  "; p[0x3B:0x40]=b"NEWE\0"; p[0x40:0x40+4*len(c)]=struct.pack(">%dI"%len(c),*c); put("cal.z64",bytes(p),sys="N64",addr=0xA0100100,order="be")
json.dump(H,open(os.path.join(out,"roms.json"),"w"),indent=1)
