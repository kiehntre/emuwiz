# EXCALIBUR Phase 4: universal emulator memory — research report (2026-12-01)

Evidence levels, used throughout: **[cal]** run here with a self-made calibration ROM · **[sweep]** loaded here with synthetic content ·
**[source]** read in upstream source · **[static]** found in an installed binary · **[unverified]**.
**Nothing here was verified with a real game.** Production untouched; no Cargo build; nothing pushed or installed.

## 1. Recommendation

Keep EmuWiz's `archivefs-memscan` engine and `MemoryBackend` trait. Add (a) **generated address bindings** and (b) **stock RetroArch
CORE_MEMORY and CORE_RAM** over the existing stdin session. Do this first. The proxy core stays an optional later development, only if the
standard interface proves insufficient. No fork, no new frontend, no engine per emulator.

Why this is enough to start:
1. `READ_CORE_MEMORY` needs a memory map that the Mega Drive and SNES cores tested do not publish. `READ_CORE_RAM`/`WRITE_CORE_RAM` fall back to
   the core's SYSTEM_RAM when no achievements game is loaded (RetroArch v1.22.2 `cheevos.c`, `rc_libretro.c`) [source]. On stock
   RetroArch 1.21.0 it read, wrote (the game CPU reacted), paused and stepped on genesis_plus_gx, picodrive, snes9x, mednafen_pce,
   gambatte and quicknes [cal].
2. Bindings can be generated. A headless libretro host plus calibration ROMs found region, base and byte layout with no core-specific
   table: **84 core/platform pairs (43 native, 41 Flatpak), 11 platforms**, each passing the same read, 16-bit differential search and
   write test in a fresh process [cal]. Attempted: 62 native, 55 Flatpak; the rest refused the ROM, crashed in the host, need firmware or a GPU,
   or showed no pattern.
3. rcheevos (MIT) gives the region list for **62 platforms**, extracted automatically [source]. Every measured full-region base equals an
   rcheevos start address; the 16 other bindings are 256-byte NES page descriptors of a region that does agree.

GBA uses `CORE_MEMORY` (mgba and others publish a map), not `CORE_RAM`. mgba answered over stdin on 1.21.0 here and in EXCALIBUR's later
probe; Phase 1 saw no answers, and that difference is unexplained.

## 2. Requirements for the first implementation (keep all)

| Requirement | Reason |
|---|---|
| **Bounds in our client.** A request must lie inside a SYSTEM_RAM size measured for the same core hash, and the size must be non-zero | 64 bytes asked at the last byte of a 64 KiB block returned 64 bytes, so RetroArch does not clip [cal]; the write has the same gap [source] |
| **Refuse `CORE_RAM` when SYSTEM_RAM is empty or unknown** | native mgba 0.10.2 exposes no SYSTEM_RAM for GBA (the Flatpak 0.11 build exposes 32 KiB); offset 0 returned `FF` and the write test did not reach work RAM [cal]. By source the next block is SAVE RAM [source] |
| **Byte layout is part of the binding** | 3 of 3 Mega Drive cores store 68000 words swapped (`AD DE EF BE`) [cal]; a byte write to the plain address hits its neighbour |
| **Read back every write** | `WRITE_CORE_RAM` sends no reply [source] |
| **`cheevos_enable=false` in the session** | the mapping changes once an achievements game is loaded [source] |
| **Resolved identity**: real path, SHA-256, library name and version. Keep `resolve_core`, which already refuses a link to another core | in the distro set nine core names are links: `fceumm`, `nestopia` → `mesen`; `pcsx_rearmed`, `mednafen_psx_hw` → `mednafen_psx`; `mupen64plus_next` → `parallel_n64`; `mame` → `mame2003_plus`; `melondsds` → `desmume`; `bluemsx` → `fmsx`; `stella` → `stella2023` |
| **Never use `.info` as a capability** | claimed but absent at runtime for over 20 cores per install, present but unclaimed for 12–13 [sweep] |
| **Session verification** (map check, canary, per-write identity, confirmation, journal) stays as in Cheat Finder | Atlas data is a hypothesis; a mismatch refuses the session |
| **No live writes to save RAM, ROM or I/O** | Atlas marks them refused |
| **Explicit address kind** | MAME Lua `readv` uses CPU-logical `0x2200` where libretro uses physical `0x1F0200` on PC Engine [cal] |

## 3. Architecture

```
GUI / CLI / (later PROMETHEUS)
  archivefs-memscan: snapshot, scans, differential, conditions, pointers          exists, extend
  Cheat plan: hardware address + width + condition + verification stage           new, small
  Binding layer: (platform, core SHA-256 + version) -> region, base, layout       new, generated data
  Adapters, capabilities measured per session:
     ra-stdin CORE_MEMORY / CORE_RAM                                              FIRST
     gdb | mame-lua | pine | ppsspp-ws | azahar-rpc | qmp                         later, as wanted
     proxy core                                                                   optional
  Executors: native cheat file / core cheat engine in normal play; live freeze only inside a finder session
```

Four address kinds are kept apart: hardware, frontend, RetroAchievements offset, core offset. Host-process pointers are never stored or exported.
The same calibration ROM worked at the same hardware address in MAME and in libretro cores [cal]; a real game needs the same ROM revision
and a fresh check in the target. Banked windows stay "bank unknown".

**Alternatives.** *Proxy core* [cal, 7 systems in stock RetroArch]: exact frame step, end-of-frame and conditional freeze, synthesised map, bounded
access; but it sits between the player's RetroArch and the core, so it is Tier A and an install decision. *BizHawk, Mesen2* as a lab: useful for tracing, not needed
yet, not run here. *Forking RetroArch, patching cores, own frontend*: nothing found requires it. *Cheat Engine style host scanning*: addresses are not portable; rejected as a base.

## 4. Transports

| Transport | Reach | Evidence | Debugging |
|---|---|---|---|
| RetroArch `CORE_MEMORY` | 36 native / 39 Flatpak cores exposed a map [sweep] | GB, NES [cal]; EmuWiz uses it today | none |
| RetroArch `CORE_RAM` | 46 / 48 more exposed SYSTEM_RAM only [sweep] | 6 cores [cal] | none |
| Proxy core | any core that exposes memory | 7 systems [cal] | none |
| GDB remote protocol | one client. Strings in melonDS, Azahar, Cemu, Vita3K, RPCS3, xemu, DuckStation, MAME [static]; stub files in Dolphin, DuckStation, Azahar, Cemu and Vita3K source | mGBA [cal]: read, write, search, and a write watchpoint that named the guest instruction. No frame step: a short continue may run nothing | breakpoints, watchpoints |
| MAME Lua | MAME machines | Mega Drive, NES, Game Gear, PCE, Atari 2600 [cal] | current PC read; breakpoints [unverified] |
| PINE | PCSX2, RPCS3 | opcodes [source]; PCSX2/RPCS3 strings [static]; not run. DuckStation's current source has no PINE file | none |
| PPSSPP WebSocket | PPSSPP | read, write, search, CPU and memory breakpoints [source]; strings [static] | yes |
| Azahar UDP RPC | Azahar | [source], [static] | none |
| xemu QMP/GDB, VICE binary monitor | xemu, VICE | [static] | [unverified] |
| No external interface found | Ryujinx (has GDB words), shadPS4, Xenia, FS-UAE, Hatari, DOSBox, ScummVM, Caprice32 | strings only [static]; Dolphin, Eden and one PPSSPP file not unpacked | – |

No installed core contains `hc_set_debugger`, and RetroArch offers no breakpoints [static/source].

**Native cheat engines as executor** [cal, Flatpak cores]: a generated code worked in SNES 6/6, Mega Drive 3/3, NES 3/4, GBA 3/4, PS1 1/1, PCE 2/4, SMS 1/4, GG 1/3 cores.
GB (6) and GBC (4): none; the ROM disables interrupts and GameShark hooks VBlank, which is a likely cause, not a shown one. A miss may
also be a code format I did not try.

## 5. Reuse and licences

| Resource | Licence | Use |
|---|---|---|
| rcheevos, `libretro.h`, PINE | MIT | regions, header, protocol; condition grammar later |
| Dolphin Memory Engine | MIT | method only |
| Ghidra | Apache-2.0 | external analysis tool |
| mGBA; PCSX2, Mesen2 (archived upstream), Azahar; RPCS3 | MPL-2.0; GPL-3.0; GPL-2.0 | separate programs; copy no code |
| libretro-database cheats | CC-BY-SA-4.0 | with attribution and share-alike |
| BizHawk | its own notice calls the repository "an illegal combination"; C# frontend MIT | optional external program, never bundled |
| DuckStation | CC BY-NC-ND 4.0 | external interface only |
| genesis_plus_gx, snes9x, MAME, Dolphin, PPSSPP | no single SPDX licence detected by GitHub | never redistribute; use the player's install |
| Cheat Engine | none detected by GitHub | no code |
| GameHacking.org, RetroAchievements code notes | terms not established (the RetroAchievements terms page refused the fetch) | no scraping or redistribution |

## 6. Stages (rough effort, one session, without reviews and CI; nothing started)

| Stage | Content | Effort |
|---|---|---|
| A | Binding loader, generated data, bounded `CORE_RAM`, layout; Mega Drive, SNES, then PCE, SMS, GG | 3–5 days, Tier A |
| B | GBA through `CORE_MEMORY`, after the old no-reply case is explained | 1–2 days |
| C | Calibration runner as a developer tool; **real-game verification** per platform | 2–4 days |
| D | Multi-byte, pointer, condition model; native code generators | 5–8 days |
| E | GDB adapter, mGBA first ("what writes this") | 3–4 days |
| F | PINE, PPSSPP | 4–6 days, needs scratch homebrew |
| G | MAME Lua, Azahar, xemu, VICE | 2–3 days each |

Searches, memory viewer, pointer discovery, teleport, physics and debug-menu values need only A–D. Tracing, breakpoints and reversible instruction patches
need E, MAME or PPSSPP. PROMETHEUS can later consume these layers; no AI work was done.

## 7. Limits

- Calibration ROMs only: one address per region verified; region length is the core's own claim; banking beyond the region list is not mapped.
- 91 native and 93 Flatpak cores did not run here (content refused, no usable extension, GPU or firmware needed, or a crash in my host). `none_seen` used synthetic content.
- Flatpak RetroArch 1.22.2 was not driven; its cores ran in the host. `READ_CORE_RAM` is in its binary [static].
- N64, Saturn, Dreamcast, GameCube and newer: no runtime proof. PS1: Flatpak `pcsx_rearmed` only.
- EmuWiz side: 89 platforms, 51 in the launch map, 32 with core hints, 23 with a hinted core that exposed memory [sweep], 11 calibrated (generated by `tools/compare_emuwiz.py`). Upstream lists 350 cores; 124 are in neither install.

See `README.md` to reproduce, `VERIFIED-CALIBRATION.md` for the verified rows, and `atlas/` for the schema and examples. The full generated atlas is not published. The raw inputs (static scans, sweeps, calibrations) are not in the repository; the commands in `README.md` recreate them.
