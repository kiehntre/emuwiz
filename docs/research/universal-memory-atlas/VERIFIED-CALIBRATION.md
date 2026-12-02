# Verified by calibration ROM (generated; sections 1 and 2 of the capability matrix)

Evidence levels: **calibration ROM** = run here with a self-made ROM; **sweep** = loaded here with synthetic content; **static** = read from the binary, never run. **No row was verified with a real game.**

## 1. Core/platform pairs verified by calibration ROM (headless host)

For each row: pattern found at the hardware address, 16-bit differential search found the counter, and the game CPU reacted to a write. `Stock route` is the RetroArch command the exposed memory would allow; it was run in RetroArch itself only for the cores in section 2. `Native cheat` = the core's own cheat engine ran a generated code (Flatpak builds only).

| Platform | Core | Install | Library version | Stock route | RAM base | Byte layout | Native cheat |
|---|---|---|---|---|---|---|---|
| A2600 | stella (link to stella2023_libretro.so) | native | 7.0_pre 2c9fac4 | core_ram | 0x80 | id | not tested |
| A2600 | stella2014 | flatpak | 3.9.3 7d1361e | core_ram | 0x80 | id | not shown |
| A2600 | stella2014 | native | 3.9.3 eed47e1 | core_ram | 0x80 | id | not tested |
| A2600 | stella2023 | flatpak | 7.0_pre ba52c43 | core_ram | 0x80 | id | not shown |
| A2600 | stella2023 | native | 7.0_pre 2c9fac4 | core_ram | 0x80 | id | not tested |
| GB | DoubleCherryGB | flatpak | v0.19.0 493a9ab | core_memory | 0xc000 | id | not shown |
| GB | DoubleCherryGB | native | v0.19.0 8054b6f | core_memory | 0xc000 | id | not tested |
| GB | gambatte | flatpak | v0.5.0-netlink d9d6cd0 | core_ram | 0xc000 | id | not shown |
| GB | gambatte | native | v0.5.0 | core_ram | 0xc000 | id | not tested |
| GB | gearboy | flatpak | 3.8.15-9-g64f5173 | core_ram | 0xc000 | id | not shown |
| GB | gearboy | native | 3.8.6-8-ga642d91 | core_ram | 0xc000 | id | not tested |
| GB | sameboy | flatpak | 1.0.3 8230189 | core_ram | 0xc000 | id | not shown |
| GB | sameboy | native | 1.0.3 8230189 | core_ram | 0xc000 | id | not tested |
| GB | tgbdual | flatpak | v0.8.3 0392c9c | core_ram | 0xc000 | id | not shown |
| GB | tgbdual | native | v0.8.3 bf816b0 | core_ram | 0xc000 | id | not tested |
| GB | vbam | flatpak | 2.1.3 115defb | core_ram | 0xc000 | id | not shown |
| GB | vbam | native | 2.1.3 e8b2875 | core_ram | 0xc000 | id | not tested |
| GBA | gpsp | flatpak | v1.1.0-8d268a6 | core_memory | 0x3000000 | id | yes |
| GBA | gpsp | native | v1.1.0-2db57b1 | core_memory | 0x3000000 | id | not tested |
| GBA | mednafen_gba | native | v0.9.36 145d488 | core_memory | 0x3000000 | id | not tested |
| GBA | mgba | flatpak | 0.11-219-e31759b | core_memory | 0x3000000 | id | yes |
| GBA | mgba | native | 0.10.2 | core_memory | 0x3000000 | id | not tested |
| GBA | vba_next | flatpak | v1.0.2 | core_memory | 0x3000000 | id | yes |
| GBA | vba_next | native | v1.0.2 | core_memory | 0x3000000 | id | not tested |
| GBA | vbam | flatpak | 2.1.3 115defb | core_memory | 0x3000000 | id | not shown |
| GBA | vbam | native | 2.1.3 e8b2875 | core_memory | 0x3000000 | id | not tested |
| GBC | gambatte | flatpak | v0.5.0-netlink d9d6cd0 | core_ram | 0xc000 | id | not shown |
| GBC | gambatte | native | v0.5.0 | core_ram | 0xc000 | id | not tested |
| GBC | gearboy | flatpak | 3.8.15-9-g64f5173 | core_ram | 0xc000 | id | not shown |
| GBC | gearboy | native | 3.8.6-8-ga642d91 | core_ram | 0xc000 | id | not tested |
| GBC | sameboy | flatpak | 1.0.3 8230189 | core_ram | 0xc000 | id | not shown |
| GBC | sameboy | native | 1.0.3 8230189 | core_ram | 0xc000 | id | not tested |
| GBC | vbam | flatpak | 2.1.3 115defb | core_ram | 0xc000 | id | not shown |
| GBC | vbam | native | 2.1.3 e8b2875 | core_ram | 0xc000 | id | not tested |
| GG | gearsystem | flatpak | 3.9.18-8-g2537529 | core_ram | 0xc000 | id | not shown |
| GG | gearsystem | native | 3.9.9-9-g018c248 | core_ram | 0xc000 | id | not tested |
| GG | genesis_plus_gx | flatpak | v1.7.4 c2838c7 | core_ram | 0xc000 | id | yes |
| GG | genesis_plus_gx | native | v1.7.4 20221128 | core_ram | 0xc000 | id | not tested |
| GG | smsplus | flatpak | 1.8 3844b46 | core_ram | 0xc000 | id | not shown |
| GG | smsplus | native | 1.8 6dc7119 | core_ram | 0xc000 | id | not tested |
| MD | genesis_plus_gx | flatpak | v1.7.4 c2838c7 | core_ram | 0xff0000 | swap16 | yes |
| MD | genesis_plus_gx | native | v1.7.4 20221128 | core_ram | 0xff0000 | swap16 | not tested |
| MD | genesis_plus_gx_wide | flatpak | v1.7.4 b7ad005 | core_ram | 0xff0000 | swap16 | yes |
| MD | genesis_plus_gx_wide | native | v1.7.4 487330a | core_ram | 0xff0000 | swap16 | not tested |
| MD | picodrive | flatpak | 2.05-ab02114 | core_ram | 0xff0000 | swap16 | yes |
| MD | picodrive | native | 2.05-f0d4a01 | core_ram | 0xff0000 | swap16 | not tested |
| NES | fceumm | flatpak | (SVN) 236ccdf | core_ram | 0x0 | id | yes |
| NES | fceumm (link to mesen_libretro.so) | native | 0.9.9 | core_ram | 0x0 | id | not tested |
| NES | mesen | flatpak | 0.9.9 | core_ram | 0x0 | id | yes |
| NES | mesen | native | 0.9.9 | core_ram | 0x0 | id | not tested |
| NES | nestopia | flatpak | 1.99.0 5265136 | core_ram | 0x0 | id | yes |
| NES | nestopia (link to mesen_libretro.so) | native | 0.9.9 | core_ram | 0x0 | id | not tested |
| NES | quicknes | flatpak | 1.0-WIP 26bb785 | core_ram | 0x0 | id | not shown |
| NES | quicknes | native | 1.0-WIP a0ec494 | core_ram | 0x0 | id | not tested |
| PCE | geargrafx | flatpak | 1.7.22-6-g5ebecbe | core_ram | 0x1f0000 | id | not shown |
| PCE | geargrafx | native | 1.7.9-10-g678909c | core_ram | 0x1f0000 | id | not tested |
| PCE | mednafen_pce | flatpak | v1.29.0 6d6a35e | core_ram | 0x1f0000 | id | not shown |
| PCE | mednafen_pce | native | v1.29.0 ae99235 | core_ram | 0x1f0000 | id | not tested |
| PCE | mednafen_pce_fast | flatpak | v1.31.0.0 | core_ram | 0x1f0000 | id | yes |
| PCE | mednafen_pce_fast | native | v0.9.38.7 | core_ram | 0x1f0000 | id | not tested |
| PCE | mednafen_supergrafx | flatpak | v1.29.0 3c6fcd3 | core_ram | 0x1f0000 | id | yes |
| PCE | mednafen_supergrafx | native | v1.29.0 3c6fcd3 | core_ram | 0x1f0000 | id | not tested |
| PS1 | pcsx_rearmed | flatpak | r26 8625c39 | core_ram | 0x80000000 | id | yes |
| SMS | gearsystem | flatpak | 3.9.18-8-g2537529 | core_ram | 0xc000 | id | not shown |
| SMS | gearsystem | native | 3.9.9-9-g018c248 | core_ram | 0xc000 | id | not tested |
| SMS | genesis_plus_gx | flatpak | v1.7.4 c2838c7 | core_ram | 0xc000 | id | yes |
| SMS | genesis_plus_gx | native | v1.7.4 20221128 | core_ram | 0xc000 | id | not tested |
| SMS | picodrive | flatpak | 2.05-ab02114 | core_ram | 0xc000 | id | not shown |
| SMS | picodrive | native | 2.05-f0d4a01 | core_ram | 0xc000 | id | not tested |
| SMS | smsplus | flatpak | 1.8 3844b46 | core_ram | 0xc000 | id | not shown |
| SMS | smsplus | native | 1.8 6dc7119 | core_ram | 0xc000 | id | not tested |
| SNES | bsnes2014_balanced | flatpak | v094 (Balanced) 3c1394e | core_ram | 0x7e0000 | id | yes |
| SNES | bsnes2014_balanced | native | v094 (Balanced) 7ed320d | core_ram | 0x7e0000 | id | not tested |
| SNES | bsnes_mercury_balanced | flatpak | v094 (Balanced) 79d7f9d | core_ram | 0x7e0000 | id | yes |
| SNES | bsnes_mercury_balanced | native | v094 (Balanced) | core_ram | 0x7e0000 | id | not tested |
| SNES | mednafen_snes | native | v0.9.26 e2b7694 | core_ram | 0x7e0000 | id | not tested |
| SNES | mesen-s | flatpak | 0.4.0 | core_ram | 0x7e0000 | id | yes |
| SNES | mesen-s | native | 0.4.0 | core_ram | 0x7e0000 | id | not tested |
| SNES | snes9x | flatpak | 1.63 890b5d4 | core_ram | 0x7e0000 | id | yes |
| SNES | snes9x | native | 1.61 | core_ram | 0x7e0000 | id | not tested |
| SNES | snes9x2002 | flatpak | 7.2.0 | core_ram | 0x7e0000 | id | yes |
| SNES | snes9x2002 | native | 7.2.0 | core_ram | 0x7e0000 | id | not tested |
| SNES | snes9x2005 | flatpak | v1.36 deb49d8 | core_ram | 0x7e0000 | id | yes |
| SNES | snes9x2005 | native | v1.36 b603569 | core_ram | 0x7e0000 | id | not tested |

## 2. Transports measured (calibration ROM)

| Transport | Core / machine | ROM | Pattern | Counter or search | Write seen by game | Pause and step | Freeze |
|---|---|---|---|---|---|---|---|
| RetroArch 1.21.0 stdin CORE_RAM | genesis_plus_gx_libretro.so | cal.md | addeefbe02010403 | yes | yes | yes / yes | not tested |
| RetroArch 1.21.0 stdin CORE_RAM | picodrive_libretro.so | cal.md | addeefbe02010403 | yes | yes | yes / yes | not tested |
| RetroArch 1.21.0 stdin CORE_RAM | snes9x_libretro.so | cal.sfc | deadbeef01020304 | yes | yes | yes / yes | not tested |
| RetroArch 1.21.0 stdin CORE_RAM | gambatte_libretro.so | cal.gb | deadbeef01020304 | yes | yes | yes / yes | not tested |
| RetroArch 1.21.0 stdin CORE_RAM | mgba_libretro.so | cal.gba | ffffffffffffffff | no | NO (did not reach work RAM) | yes / no | not tested |
| RetroArch 1.21.0 stdin CORE_RAM | quicknes_libretro.so | cal.nes | deadbeef01020304 | yes | yes | yes / yes | not tested |
| RetroArch 1.21.0 stdin CORE_RAM | mednafen_pce_libretro.so | cal.pce | deadbeef01020304 | yes | yes | yes / yes | not tested |
| RetroArch 1.21.0 + proxy core | genesis_plus_gx_libretro.so | cal.md | deadbeef01020304 | yes | yes | yes / exact yes | yes, conditional yes |
| RetroArch 1.21.0 + proxy core | picodrive_libretro.so | cal.md | deadbeef01020304 | yes | yes | yes / exact yes | yes, conditional yes |
| RetroArch 1.21.0 + proxy core | snes9x_libretro.so | cal.sfc | deadbeef01020304 | yes | yes | yes / exact yes | yes, conditional yes |
| RetroArch 1.21.0 + proxy core | gambatte_libretro.so | cal.gb | deadbeef01020304 | yes | yes | yes / exact yes | yes, conditional yes |
| RetroArch 1.21.0 + proxy core | mgba_libretro.so | cal.gba | efbeadde04030201 | yes | yes | yes / exact yes | yes, conditional yes |
| RetroArch 1.21.0 + proxy core | mednafen_pce_libretro.so | cal.pce | deadbeef01020304 | yes | yes | yes / exact yes | yes, conditional yes |
| RetroArch 1.21.0 + proxy core | stella2014_libretro.so | cal.a26 | deadbeef01020304 | yes | yes | yes / exact yes | yes, conditional yes |
| MAME 0.264 Lua | MAME Lua genesis | - | yes | yes | yes | frames | yes |
| MAME 0.264 Lua | MAME Lua nes | - | yes | yes | yes | frames | yes |
| MAME 0.264 Lua | MAME Lua gamegear | - | yes | yes | yes | frames | yes |
| MAME 0.264 Lua | MAME Lua pce | - | yes | yes | yes | frames | yes |
| MAME 0.264 Lua | MAME Lua a2600 | - | yes | yes | yes | frames | yes |
| mGBA GDB | mGBA GDB | - | yes | yes | yes | no frame step; write watchpoint gave the guest PC | not offered |
