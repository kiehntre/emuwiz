#!/usr/bin/env python3
"""A scratch FUSE folder that behaves like remote storage whose item has aged out.

Original fixture, CC0-1.0. Needs a Python FUSE binding: `mfusepy` (which
Ratarmount ships) or `fusepy`. Installs nothing and touches nothing outside the
three folders it is given.

    python3 -I unavailable_source_fixture.py MOUNTPOINT --backing DIR --control DIR

Every regular file in BACKING, and in its folders one level down (so a game can
sit in a folder named after its system), appears in MOUNTPOINT, read-only. The
directory entries always answer at once (`stat` and listings work), as a
debrid or Usenet mount's do after the data behind them has gone. What a read
of a file does is chosen by a word in CONTROL, re-read on every read so it can
be switched while mounted:

    CONTROL/<file name>.mode   for one file, else
    CONTROL/mode               for every file (default: deliver)

    deliver   read the bytes from BACKING
    stall     block the read until the mode changes (at most 10 minutes),
              as a FUSE read of an expired remote item does
    eio       fail the read with EIO
    empty     answer the read with no bytes (listed size, nothing delivered)

Every read is appended to CONTROL/reads.log as `<file> <offset> <size> <mode>`,
so a check of how much a reader asked for needs no access to the reader.

`direct_io` keeps the kernel from answering a later read from pages an
earlier `deliver` read left in its cache, so switching to `stall` takes effect
at once. Unmount with `fusermount -u MOUNTPOINT` (the mountpoint itself, never
another); a stalled read is released first by writing `deliver` to the mode.
"""

import argparse
import errno
import os
import stat
import sys
import threading
import time

try:
    import mfusepy as fuse
except ImportError:  # pragma: no cover - depends on the machine
    import fuse  # fusepy

STALL_LIMIT_SECONDS = 600.0
STALL_POLL_SECONDS = 0.2
MODES = ("deliver", "stall", "eio", "empty")


class UnavailableSource(fuse.Operations):
    use_ns = True

    def __init__(self, backing, control):
        self.backing = os.path.realpath(backing)
        self.control = os.path.realpath(control)
        self.log_lock = threading.Lock()

    def _parts(self, path):
        parts = [part for part in path.split("/") if part]
        if len(parts) > 2 or any(part.startswith(".") for part in parts):
            raise fuse.FuseOSError(errno.ENOENT)
        return parts

    def _folder(self, path):
        parts = self._parts(path)
        if len(parts) > 1:
            raise fuse.FuseOSError(errno.ENOTDIR)
        full = os.path.join(self.backing, *parts)
        if not os.path.isdir(full) or os.path.islink(full):
            raise fuse.FuseOSError(errno.ENOENT)
        return full

    def _file(self, path):
        parts = self._parts(path)
        full = os.path.join(self.backing, *parts)
        if not parts or not os.path.isfile(full) or os.path.islink(full):
            raise fuse.FuseOSError(errno.ENOENT)
        return parts[-1], full

    def mode(self, name):
        for candidate in (f"{name}.mode", "mode"):
            try:
                with open(os.path.join(self.control, candidate), encoding="ascii") as handle:
                    word = handle.read().strip()
            except OSError:
                continue
            if word in MODES:
                return word
        return "deliver"

    def _log(self, name, offset, size, mode):
        with self.log_lock, open(os.path.join(self.control, "reads.log"), "a", encoding="utf-8") as log:
            log.write(f"{name} {offset} {size} {mode} {time.time():.3f}\n")

    def getattr(self, path, fh=None):
        parts = self._parts(path)
        full = os.path.join(self.backing, *parts)
        if len(parts) < 2 and os.path.isdir(full) and not os.path.islink(full):
            info = os.stat(full)
            return {
                "st_mode": stat.S_IFDIR | 0o555,
                "st_nlink": 2,
                "st_uid": os.getuid(),
                "st_gid": os.getgid(),
                "st_mtime": info.st_mtime_ns,
                "st_atime": info.st_atime_ns,
                "st_ctime": info.st_ctime_ns,
            }
        _, full = self._file(path)
        info = os.stat(full)
        return {
            "st_mode": stat.S_IFREG | 0o444,
            "st_nlink": 1,
            "st_size": info.st_size,
            "st_uid": os.getuid(),
            "st_gid": os.getgid(),
            "st_mtime": info.st_mtime_ns,
            "st_atime": info.st_atime_ns,
            "st_ctime": info.st_ctime_ns,
        }

    def readdir(self, path, fh):
        folder = self._folder(path)
        top = folder == self.backing
        names = []
        for name in sorted(os.listdir(folder)):
            full = os.path.join(folder, name)
            if name.startswith(".") or os.path.islink(full):
                continue
            if os.path.isfile(full) or (top and os.path.isdir(full)):
                names.append(name)
        return [".", "..", *names]

    def open(self, path, flags):
        self._file(path)
        if flags & (os.O_WRONLY | os.O_RDWR | os.O_APPEND | os.O_TRUNC | os.O_CREAT):
            raise fuse.FuseOSError(errno.EROFS)
        return 0

    def read(self, path, size, offset, fh):
        name, full = self._file(path)
        mode = self.mode(name)
        self._log(name, offset, size, mode)
        if mode == "stall":
            until = time.monotonic() + STALL_LIMIT_SECONDS
            while self.mode(name) == "stall" and time.monotonic() < until:
                time.sleep(STALL_POLL_SECONDS)
            mode = self.mode(name)
            if mode == "stall":
                raise fuse.FuseOSError(errno.ETIMEDOUT)
        if mode == "eio":
            raise fuse.FuseOSError(errno.EIO)
        if mode == "empty":
            return b""
        with open(full, "rb") as handle:
            handle.seek(offset)
            return handle.read(size)

    def statfs(self, path):
        return {"f_bsize": 4096, "f_frsize": 4096, "f_namemax": 255}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("mountpoint")
    parser.add_argument("--backing", required=True)
    parser.add_argument("--control", required=True)
    args = parser.parse_args(argv)
    for folder in (args.mountpoint, args.backing, args.control):
        if not os.path.isdir(folder) or os.path.islink(folder):
            sys.exit(f"not a real folder: {folder}")
    if os.path.ismount(args.mountpoint) or os.listdir(args.mountpoint):
        sys.exit(f"refusing a mountpoint that is mounted or not empty: {args.mountpoint}")
    fuse.FUSE(
        UnavailableSource(args.backing, args.control),
        args.mountpoint,
        foreground=True,
        nothreads=False,
        ro=True,
        direct_io=True,
        fsname="emuwiz-unavailable-fixture",
        subtype="emuwiz-unavailable-fixture",
    )


if __name__ == "__main__":
    main()
