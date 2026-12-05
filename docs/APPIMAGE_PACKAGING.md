# EmuWiz AppImage packaging

Build the V1 x86_64 AppImage from a clean Linux worktree with an approved host
`appimagetool` 1.9.1, the pinned type-2 runtime 20251108, Rust/Cargo, Bash, `install`,
`sha256sum`, and `realpath`:

```sh
CARGO_BUILD_JOBS=2 packaging/appimage/build-appimage.sh \
  --appimagetool /absolute/path/to/appimagetool \
  --runtime-file /absolute/path/to/runtime-x86_64 \
  --output-dir "$PWD/dist"
```

The output is `EmuWiz-x86_64.AppImage` and its `.sha256` companion. The
existing tarball plus `install.sh` release path remains supported and is not
replaced.

## Packaging-tool provenance

The canonical x86_64 inputs are recorded in
[`packaging/appimage/tooling.lock`](../packaging/appimage/tooling.lock):

- `appimagetool` 1.9.1 from the official AppImage release, SHA-256
  `ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0`.
- type-2 runtime 20251108 from the official AppImage release, SHA-256
  `2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d`.

Both use immutable tagged release URLs, never `latest` or `continuous`. The
hashes were independently computed from the downloaded official assets and, on
2026-12-04, matched against the upstream GitHub release API's published asset
`digest` for both releases (1.9.1 was still the newest tagged appimagetool
release). Print the exact provenance used by the builder with:

```sh
packaging/appimage/build-appimage.sh --print-tooling
```

The preferred local cache is
`$XDG_CACHE_HOME/emuwiz/appimage-tools` (or
`$HOME/.cache/emuwiz/appimage-tools`) with `appimagetool-x86_64.AppImage` and
`runtime-x86_64`. The cache is not committed. Manual restoration uses the URLs
in `tooling.lock`; either cached file may be used automatically or supplied
explicitly with `--appimagetool`/`--runtime-file`. Supplied or cached files are refused unless their SHA-256
matches the lock file.

To restore the cache, or any empty directory, with exactly the pinned assets:

```sh
packaging/appimage/fetch-tooling.sh --dest "$HOME/.cache/emuwiz/appimage-tools"
```

`fetch-tooling.sh` accepts only the tagged official `AppImage/appimagetool` and
`AppImage/type2-runtime` release URLs whose tag equals the pinned version, gives a
download its final name only after its SHA-256 matches, discards a mismatching
download, and never overwrites an existing file that differs from the pin. It never
executes what it downloads. `packaging/appimage/test-fetch-tooling.sh` checks its
refusals offline.

### Release workflow

The `appimage` job in `.github/workflows/release.yml` runs after the `release`
job, only for `v*` tag pushes and manual dispatch (never for pull requests). It
downloads the release tarball the `release` job just published, checks its
`.sha256`, fetches the pinned tooling with `fetch-tooling.sh`, packages the
tarball's exact `bin/emuwiz` and `bin/emuwiz-cli` with
`build-appimage.sh --prebuilt-bin-dir` (no second Cargo build), verifies the
result with `verify-appimage.sh`, and uploads `EmuWiz-x86_64.AppImage` and its
basename-form `.sha256` to the same GitHub Release. Tags created before this job
existed cannot build an AppImage, because their builder lacks `--prebuilt-bin-dir`.

### Updating the pin (controlled updates, no permanent freeze)

Owner decision 2026-12-04: the packaging tool is pinned in CI, and updates are
allowed in a controlled way rather than frozen forever. To move to a newer
upstream release:

1. Change `tooling.lock` in a pull request: version, the tagged release URL, and
   the SHA-256. Never a floating `latest`/`continuous` URL; `fetch-tooling.sh`
   refuses one.
2. Take each SHA-256 from the upstream release's published asset digest (GitHub
   release API `digest` field), and confirm it by running `fetch-tooling.sh`
   into an empty directory.
3. Name the new version and the checksum source in the PR description and in this
   document, and build an AppImage with the new pin locally (`build-appimage.sh`
   in a clean worktree) before the next release tag uses it.

The AppDir contains only `emuwiz`, the `emuwiz-cli` support companion, desktop
metadata, and EmuWiz icons. It intentionally contains no graphics/display
libraries, FUSE tools, `ratarmount`, `7z`, emulator binaries, or emulator
AppImages. EmuWiz therefore continues to use the host GPU/display stack and
the user's existing emulator and archive-mount tooling.

AppImage's own runtime mount is distinct from EmuWiz archive mounting:
`ratarmount`, FUSE kernel support, and `fusermount3`/an unmount fallback still
need to be present on the host for archive mounting. On systems without the
AppImage runtime's legacy FUSE compatibility library, use the supported
extract-and-run fallback:

```sh
APPIMAGE_EXTRACT_AND_RUN=1 ./EmuWiz-x86_64.AppImage
```

`AppRun` only executes the bundled GUI; it does not rewrite HOME, XDG paths,
PATH, or graphics-library paths. The package remains unsandboxed, so normal
access to arbitrary user-selected folders, `/mnt`, removable media, NAS mounts,
RomM/ES-DE destinations, and emulator configuration remains available. Normal
EmuWiz config/data resolution remains under the user's home directory (with
the existing legacy ArchiveFS compatibility fallback), never in AppDir.

The V1 update policy is manual download-and-replace. There is no updater,
zsync, AppImageUpdate integration, or background update service.

Validate a produced artifact without opening the GUI:

```sh
packaging/appimage/verify-appimage.sh \
  --checksum dist/EmuWiz-x86_64.AppImage.sha256 \
  dist/EmuWiz-x86_64.AppImage
```

The builder uses both `appimagetool` and its type-2 runtime as explicit host
build dependencies; it never downloads or vendors executable packaging inputs
itself. It may use the documented cache, explicitly supplied paths, or files
fetched by `fetch-tooling.sh`, but never a different or unpinned tool.

<!-- CodeQL required-check verification 2026-12-05 (test PR, not for merge) -->
