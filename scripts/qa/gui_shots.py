#!/usr/bin/env python3
"""Screenshot the EmuWiz GUI pages in a private sandbox (never a real desktop).

Usage: gui_shots.py BINARY OUTDIR [--scales 0.8,1.5] [--size 1920x1080] [--pages Home,Library,...]

A private Xvfb display and window manager, a scratch HOME/XDG/EMUWIZ_* profile
inside a temporary folder, and bwrap with a bare /dev (no /dev/input) so a live
controller is never seen. Each page is opened by writing the saved start route
into the scratch preferences. Nothing outside the temporary folder and OUTDIR
is written. Needs: Xvfb, xfwm4, bwrap, import (ImageMagick).
"""
import argparse, json, os, subprocess, sys, time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from gui_sandbox import Sandbox  # noqa: E402

PAGES = {
    "Home": "Home",
    "Library": "BrowsePlay",
    "RenameGames": "RenameGames",
    "AllTools": {"Section": "Advanced"},
    "Settings": {"Section": "Settings"},
    "Saves": {"Section": "SavesStates"},
    "Cheats": {"Section": "CheatsMods"},
    "Emulators": {"Section": "EmulatorsFamily"},
    "Manage": {"Section": "OrganisationFamily"},
    "Problems": {"Section": "ProblemsRepair"},
    "DAT": {"Section": "DatVerification"},
}
FIRST_START = None


def first_start():
    text = Path(__file__).resolve().parents[2].joinpath("crates/archivefs-core/src/app_dirs.rs").read_text()
    marker = "FIRST_START_GUI_PREFERENCES_JSON: &str = r#\""
    start = text.index(marker) + len(marker)
    return json.loads(text[start:text.index("\"#;", start)])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("binary")
    ap.add_argument("outdir")
    ap.add_argument("--scales", default="0.8,1.5")
    ap.add_argument("--size", default="1920x1080")
    ap.add_argument("--pages", default=",".join(PAGES))
    ap.add_argument("--settle", type=float, default=6.0)
    args = ap.parse_args()
    out = Path(args.outdir)
    out.mkdir(parents=True, exist_ok=True)
    base = first_start()
    with Sandbox() as box:
        box.start_display(args.size + "x24")
        box.start_window_manager()
        time.sleep(1)
        cfg, data, cache = (box.home / n for n in ("cfg", "data", "cache"))
        for p in (cfg, data, cache):
            p.mkdir(parents=True, exist_ok=True)
        for scale in args.scales.split(","):
            for page in args.pages.split(","):
                prefs = dict(base, route=PAGES[page], ui_scale=float(scale), simple_shell=True)
                (cfg / "gui-v2.json").write_text(json.dumps(prefs))
                env = {"EMUWIZ_CONFIG_HOME": str(cfg), "EMUWIZ_DATA_HOME": str(data), "EMUWIZ_CACHE_HOME": str(cache)}
                argv = ["bwrap", "--ro-bind", "/", "/", "--dev", "/dev", "--proc", "/proc",
                        "--bind", str(box.home), str(box.home), "--bind", "/tmp/.X11-unix", "/tmp/.X11-unix",
                        "--unshare-pid", "--die-with-parent", args.binary]
                child = box.spawn(argv, env)
                time.sleep(2)
                subprocess.run(["xdotool", "search", "--name", "EmuWiz", "windowmove", "0", "0", "windowsize", *args.size.split("x")], env=box.environment(), check=False)
                time.sleep(args.settle)
                name = out / f"{page}-{int(float(scale) * 100)}.png"
                subprocess.run(["import", "-display", box.display, "-window", "root", str(name)], check=False)
                child.terminate()
                try:
                    child.wait(10)
                except subprocess.TimeoutExpired:
                    child.kill()
                print(name)


if __name__ == "__main__":
    main()
