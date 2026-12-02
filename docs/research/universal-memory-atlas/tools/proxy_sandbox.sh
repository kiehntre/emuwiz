#!/bin/bash
# ra_sandbox.sh TAG CORE ROM OFFSET LAYOUT: fresh scratch HOME, no network, /dev/input hidden, production paths read-only
set -eu
S=$EX4_SCRATCH; T=$(dirname "$(readlink -f "$0")"); H=$S/ra/$1; mkdir -p "$H"/{saves,states,system}; [ "${CORE_SRC:-}" ] && CB=(--ro-bind "$CORE_SRC" /tmp/cores) || CB=()
cat > "$H/ra.cfg" <<C
config_save_on_exit = "false"
stdin_cmd_enable = "true"
network_cmd_enable = "false"
video_driver = "gl"
video_vsync = "false"
audio_driver = "null"
audio_enable = "false"
input_driver = "x"
input_joypad_driver = "null"
pause_nonactive = "false"
quit_press_twice = "false"
libretro_info_path = "${INFO:-/usr/share/libretro/info}"
libretro_directory = "$(dirname "$2")"
savefile_directory = "/tmp/h/saves"
savestate_directory = "/tmp/h/states"
system_directory = "/tmp/h/system"
gamemode_enable = "false"
cheevos_enable = "false"
C
exec timeout 90 bwrap --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp --dir /tmp/.X11-unix --tmpfs /dev/shm --tmpfs /run --tmpfs /mnt --bind "$H" /tmp/h --ro-bind "$S/roms" /tmp/roms --ro-bind "$T" /tmp/tools "${CB[@]}" --setenv HOME /tmp/h --setenv XDG_CONFIG_HOME /tmp/h/.config --unsetenv WAYLAND_DISPLAY --unsetenv XDG_CACHE_HOME --unsetenv XDG_DATA_HOME --setenv LIBGL_ALWAYS_SOFTWARE 1 --setenv __GLX_VENDOR_LIBRARY_NAME mesa --setenv __EGL_VENDOR_LIBRARY_FILENAMES /usr/share/glvnd/egl_vendor.d/50_mesa.json --unshare-net --unshare-pid --unshare-ipc --die-with-parent --new-session dbus-run-session -- python3 -I /tmp/tools/proxy_test.py "$2" "/tmp/roms/$3" "$6" "$7" "$4" "$5" /tmp/h/out
