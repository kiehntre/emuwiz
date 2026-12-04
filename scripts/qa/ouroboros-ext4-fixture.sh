#!/usr/bin/env bash
# Disposable ext4 filesystems with real ext4 errors, for the Ouroboros test
# real_ext4_errors_stop_moves_and_permanent_removals. Needs root and makes,
# breaks and repairs filesystems, so it runs only on a throwaway GitHub-hosted
# CI machine and only ever touches its own image files.
#
#   ouroboros-ext4-fixture.sh setup DIR   two ext4 filesystems, DIR/a and DIR/b
#   ouroboros-ext4-fixture.sh DIR trigger a real ext4 error on DIR/b
#   ouroboros-ext4-fixture.sh DIR repair  unmount, e2fsck and remount DIR/b
#   ouroboros-ext4-fixture.sh DIR break   every read and write of DIR/b's device fails
#   ouroboros-ext4-fixture.sh DIR heal    the device works again
set -euo pipefail
if [[ "${GITHUB_ACTIONS:-}" != true || "${RUNNER_ENVIRONMENT:-}" != github-hosted ]]; then
    echo "refused: only for a throwaway GitHub-hosted runner" >&2
    exit 2
fi
OPTIONS=errors=continue,data=ordered
NAME=emuwiz-ouroboros-b

if [[ "${1:-}" == setup ]]; then
    dir="${2:?folder}"
    mkdir -p "$dir/a" "$dir/b"
    for n in a b; do
        truncate -s 512M "$dir/$n.img"
        mkfs.ext4 -q -F "$dir/$n.img"
    done
    mount -o "loop,$OPTIONS" "$dir/a.img" "$dir/a"
    loop=$(losetup --find --show "$dir/b.img")
    echo "$loop" >"$dir/b.loop"
    dmsetup create "$NAME" --table "0 $(blockdev --getsz "$loop") linear $loop 0"
    mount -o "$OPTIONS" "/dev/mapper/$NAME" "$dir/b"
    chmod 0777 "$dir/a" "$dir/b"
    exit 0
fi

dir="${1:?folder}"
loop=$(cat "$dir/b.loop")
size=$(blockdev --getsz "$loop")
table() {
    dmsetup suspend --noflush --nolockfs "$NAME"
    dmsetup load "$NAME" --table "$1"
    dmsetup resume "$NAME"
}
case "${2:?command}" in
    trigger)
        dev=$(basename "$(readlink -f "/dev/mapper/$NAME")")
        echo 1 >"/sys/fs/ext4/$dev/trigger_fs_error" ;;
    repair)
        umount "$dir/b"
        e2fsck -f -y "/dev/mapper/$NAME" || [[ $? -le 1 ]]
        mount -o "$OPTIONS" "/dev/mapper/$NAME" "$dir/b" ;;
    break) table "0 $size error" ;;
    heal) table "0 $size linear $loop 0" ;;
    *) echo "unknown command" >&2; exit 2 ;;
esac
