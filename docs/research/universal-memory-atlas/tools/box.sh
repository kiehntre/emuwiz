#!/bin/bash
# box.sh TAG cmd...: no network but a private loopback, /dev/input hidden, scratch HOME, read-only root
set -eu
S=$EX4_SCRATCH; T=$(dirname "$(readlink -f "$0")"); H=$S/ra/$1; shift; mkdir -p "$H"
exec timeout 120 bwrap --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --dir /tmp/.X11-unix --tmpfs /dev/shm --tmpfs /run --tmpfs /mnt --bind "$H" /tmp/h --ro-bind "$S/roms" /tmp/roms --ro-bind "$T" /tmp/tools --ro-bind "$T/../poc" /tmp/poc --ro-bind "$S/app" /tmp/app --clearenv --setenv PATH /usr/bin:/bin:/usr/games --setenv HOME /tmp/h --setenv XDG_RUNTIME_DIR /tmp/h --setenv LANG C.UTF-8 --setenv LIBGL_ALWAYS_SOFTWARE 1 --setenv __GLX_VENDOR_LIBRARY_NAME mesa --setenv __EGL_VENDOR_LIBRARY_FILENAMES /usr/share/glvnd/egl_vendor.d/50_mesa.json --unshare-net --unshare-pid --unshare-ipc --die-with-parent --new-session -- "$@"
