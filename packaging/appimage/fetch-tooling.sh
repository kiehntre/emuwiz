#!/usr/bin/env bash
# Download the exact AppImage packaging inputs pinned in tooling.lock and
# refuse anything whose SHA-256 differs. Used by the release workflow; also
# usable locally to restore the documented tooling cache.
#
# Nothing downloaded is ever executed here. A file is moved to its final name
# only after its checksum matches; a mismatching download is discarded and the
# script exits non-zero. An existing destination file is never overwritten: it
# is accepted only if it already matches the pin.
set -euo pipefail

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
LOCK_FILE="$SCRIPT_DIR/tooling.lock"
DEST=""

die() {
    printf 'appimage tooling fetch: error: %s\n' "$*" >&2
    exit 1
}

usage() {
    cat <<'EOF'
Usage: packaging/appimage/fetch-tooling.sh --dest DIR [--lock FILE]

Downloads the pinned packaging inputs from tooling.lock into DIR:
  DIR/runtime-x86_64                 (AppImage type-2 runtime, mode 0644)
  DIR/appimagetool-x86_64.AppImage   (appimagetool, mode 0755)

Each download is verified against the pinned SHA-256 before it is given its
final name. A mismatch, a non-pinned URL, or an existing file with a different
checksum is refused. Prints the verified paths on success.

Options:
  --dest DIR    Destination directory (created if missing).
  --lock FILE   Alternative lock file (tests only; default: tooling.lock).
  -h, --help    Show this help.
EOF
}

while (($#)); do
    case "$1" in
        --dest)
            (($# >= 2)) || die "--dest requires a directory"
            DEST=$2
            shift 2
            ;;
        --lock)
            (($# >= 2)) || die "--lock requires a file"
            LOCK_FILE=$2
            shift 2
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *) die "unknown argument: $1" ;;
    esac
done

[[ -n "$DEST" ]] || die "--dest DIR is required"
[[ -f "$LOCK_FILE" ]] || die "lock file missing: $LOCK_FILE"
for command in awk curl mktemp sha256sum; do
    command -v "$command" >/dev/null 2>&1 || die "required command not found: $command"
done

# Same parsing and character rules as build-appimage.sh.
lock_value() {
    local key=$1 value
    value="$(awk -F= -v wanted="$key" '$0 !~ /^[[:space:]]*#/ && $1 == wanted {print substr($0, index($0, "=") + 1); exit}' "$LOCK_FILE")"
    [[ -n "$value" && "$value" != *[!A-Za-z0-9_./:+@%,-]* ]] || die "invalid or missing $key in $LOCK_FILE"
    printf '%s' "$value"
}

# Only immutable tagged release assets of the official AppImage project are
# accepted, and the tag in the URL must equal the pinned version. This keeps
# "latest", "continuous" and any other moving or third-party source out.
check_pinned_url() {
    local label=$1 url=$2 repo=$3 version=$4 asset=$5
    local expected="https://github.com/AppImage/$repo/releases/download/$version/$asset"
    case "$version" in
        latest|continuous|nightly) die "$label version must be a fixed release tag, not '$version'" ;;
    esac
    [[ "$url" == "$expected" ]] || die "$label URL is not the pinned official release asset (expected $expected)"
}

APPIMAGETOOL_VERSION="$(lock_value APPIMAGETOOL_VERSION)"
APPIMAGETOOL_URL="$(lock_value APPIMAGETOOL_URL)"
APPIMAGETOOL_SHA256="$(lock_value APPIMAGETOOL_SHA256)"
APPIMAGE_RUNTIME_VERSION="$(lock_value APPIMAGE_RUNTIME_VERSION)"
APPIMAGE_RUNTIME_URL="$(lock_value APPIMAGE_RUNTIME_URL)"
APPIMAGE_RUNTIME_SHA256="$(lock_value APPIMAGE_RUNTIME_SHA256)"
[[ "$APPIMAGETOOL_SHA256" =~ ^[0-9a-f]{64}$ ]] || die "invalid appimagetool SHA256 in lock file"
[[ "$APPIMAGE_RUNTIME_SHA256" =~ ^[0-9a-f]{64}$ ]] || die "invalid runtime SHA256 in lock file"
check_pinned_url appimagetool "$APPIMAGETOOL_URL" appimagetool "$APPIMAGETOOL_VERSION" appimagetool-x86_64.AppImage
check_pinned_url runtime "$APPIMAGE_RUNTIME_URL" type2-runtime "$APPIMAGE_RUNTIME_VERSION" runtime-x86_64

mkdir -p -- "$DEST"
DEST="$(realpath -e -- "$DEST")"
[[ -d "$DEST" ]] || die "destination is not a directory: $DEST"

TEMP_FILES=()
cleanup() {
    local file
    for file in "${TEMP_FILES[@]}"; do
        [[ -e "$file" ]] && rm -f -- "$file"
    done
    return 0
}
trap cleanup EXIT INT TERM

fetch_one() {
    local label=$1 url=$2 expected=$3 name=$4 mode=$5
    local final="$DEST/$name" temp actual

    if [[ -e "$final" || -L "$final" ]]; then
        [[ -f "$final" && ! -L "$final" ]] || die "$final exists and is not a regular file; refusing"
        actual="$(sha256sum -- "$final" | awk '{print $1}')"
        [[ "$actual" == "$expected" ]] ||
            die "$final exists with SHA-256 $actual, not the pinned $expected; refusing to overwrite"
        chmod "$mode" -- "$final"
        printf '%s: already present and verified: %s\n' "$label" "$final"
        return 0
    fi

    temp="$(mktemp "$DEST/.$name.download.XXXXXXXX")"
    TEMP_FILES+=("$temp")
    printf '%s: downloading %s\n' "$label" "$url"
    curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location \
        --retry 3 --retry-delay 5 --connect-timeout 30 --max-time 600 \
        --output "$temp" -- "$url" || die "$label download failed"
    actual="$(sha256sum -- "$temp" | awk '{print $1}')"
    if [[ "$actual" != "$expected" ]]; then
        rm -f -- "$temp"
        die "$label checksum mismatch: expected $expected, got $actual; download discarded"
    fi
    chmod "$mode" -- "$temp"
    # -n: never replace a file that appeared meanwhile; re-check afterwards.
    mv -n -- "$temp" "$final"
    [[ ! -e "$temp" ]] || die "$final appeared during download; refusing to overwrite"
    actual="$(sha256sum -- "$final" | awk '{print $1}')"
    [[ "$actual" == "$expected" ]] || die "$final does not match the pin after rename"
    printf '%s: verified SHA-256 %s: %s\n' "$label" "$expected" "$final"
}

# Smaller asset first, so a bad pin fails before the larger download.
fetch_one "runtime $APPIMAGE_RUNTIME_VERSION" "$APPIMAGE_RUNTIME_URL" "$APPIMAGE_RUNTIME_SHA256" runtime-x86_64 0644
fetch_one "appimagetool $APPIMAGETOOL_VERSION" "$APPIMAGETOOL_URL" "$APPIMAGETOOL_SHA256" appimagetool-x86_64.AppImage 0755
