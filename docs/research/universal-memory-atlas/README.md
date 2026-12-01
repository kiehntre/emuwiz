# EXCALIBUR Phase 4 research tools (not product code)
Everything runs in a bubblewrap sandbox: no network, `/dev/input` hidden, scratch home, read-only root. Set `EX4_SCRATCH` to a private
scratch folder first. Python 3.10+ and gcc, bwrap, Xvfb; MAME/mGBA only for their own tests.

    python3 -I roms/build.py $EX4_SCRATCH/roms                                      # calibration ROMs (byte-for-byte reproducible)
    gcc -O1 -o $EX4_SCRATCH/lrhost poc/lrhost.c -ldl
    gcc -O1 -fPIC -shared -fvisibility=hidden -o $EX4_SCRATCH/proxycore.so poc/proxycore.c -ldl -lpthread
    python3 -I tools/static_cores.py CORES INFO_DIR atlas/static-NAME.json          # ELF facts, nothing executed
    python3 tools/run_calibration.py CORES atlas/calibration-NAME.json              # binding discovery
    python3 tools/host_universal.py CORES atlas/calibration-NAME.json atlas/universal-host-NAME.json
    python3 tools/sweep.py CORES atlas/sweep-NAME.json                              # every core, synthetic content
    python3 tools/cheat_translate.py CORES atlas/cheat-translate-NAME.json atlas/calibration-NAME.json
    tools/ra_sandbox.sh TAG CORE ROM OFFSET LAYOUT                                  # stock RetroArch CORE_RAM
    CORE_SRC=DIR tools/proxy_sandbox.sh TAG CORE ROM OFFSET LAYOUT HWADDR SPACE     # optional proxy core, see below
    tools/box.sh TAG python3 -I /tmp/tools/mame_test.py ...   |   .../mgba_test.py  # MAME Lua, mGBA GDB
    python3 -I tools/static_standalone.py $EX4_SCRATCH atlas/static-standalone.json
    python3 -I tools/build_atlas.py; python3 -I tools/build_matrix.py; python3 -I tools/compare_emuwiz.py INFO_DIR

The proxy core needs a folder of its own (`DIR`, shown in the sandbox as `/tmp/cores`) with its sidecar files before it can start; without
`.real` it stops at once. It must have the real core's file name (with another name the run was seen to stall). The sandbox shows the
system read-only, so `.real` may name the installed core:

    mkdir -p DIR && cp $EX4_SCRATCH/proxycore.so DIR/NAME_libretro.so
    echo CORES/NAME_libretro.so > DIR/NAME_libretro.so.real      # the core the proxy loads, an absolute path
    echo "2 ff0000" > DIR/NAME_libretro.so.map                   # optional: memory id and hex start, to publish a map (Mega Drive)
    CORE_SRC=DIR tools/proxy_sandbox.sh TAG /tmp/cores/NAME_libretro.so cal.md 256 swap16 0xff0100 r2

`atlas/rcheevos-regions.json` is generated from rcheevos `consoleinfo.c` (MIT, see `RCHEEVOS-LICENSE`). `poc/libretro.h` is MIT (libretro).

`atlas/atlas.schema.json` describes the atlas; `atlas/example-atlas.json` is a short extract. The full atlas and the raw inputs are generated
by the commands above and are not in the repository. No entry was verified with a real game, and a session must re-check every fact
before it writes.
