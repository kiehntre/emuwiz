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
    CORE_SRC=DIR tools/proxy_sandbox.sh TAG CORE ROM OFFSET LAYOUT HWADDR SPACE     # optional proxy core
    tools/box.sh TAG python3 -I /tmp/tools/mame_test.py ...   |   .../mgba_test.py  # MAME Lua, mGBA GDB
    python3 -I tools/static_standalone.py $EX4_SCRATCH atlas/static-standalone.json
    python3 -I tools/build_atlas.py; python3 -I tools/build_matrix.py; python3 -I tools/compare_emuwiz.py INFO_DIR

`atlas/rcheevos-regions.json` is generated from rcheevos `consoleinfo.c` (MIT, see `RCHEEVOS-LICENSE`). `poc/libretro.h` is MIT (libretro).

`atlas/atlas.schema.json` describes the atlas; `atlas/example-atlas.json` is a short extract. The full atlas and the raw inputs are generated
by the commands above and are not in the repository. No entry was verified with a real game, and a session must re-check every fact
before it writes.
