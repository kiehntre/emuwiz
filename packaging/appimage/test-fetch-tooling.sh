#!/usr/bin/env bash
# Offline refusal checks for fetch-tooling.sh: every case below must be
# refused before any download starts, and no file may be created or changed.
# The positive path (real download + checksum match) is exercised by the
# release workflow's AppImage job.
set -euo pipefail

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
FETCH="$SCRIPT_DIR/fetch-tooling.sh"
LOCK="$SCRIPT_DIR/tooling.lock"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/emuwiz-fetch-tooling-test.XXXXXXXX")"
trap 'rm -rf -- "$TMP"' EXIT INT TERM

fail() {
    printf 'fetch tooling test: %s\n' "$*" >&2
    exit 1
}

expect_refused() {
    local name=$1 lock=$2 dest=$3 pattern=$4 output
    if output="$("$FETCH" --dest "$dest" --lock "$lock" 2>&1)"; then
        fail "$name was accepted"
    fi
    grep -Fq -- "$pattern" <<<"$output" || fail "$name refused for the wrong reason: $output"
    if grep -Fq 'downloading' <<<"$output"; then
        fail "$name started a download before refusing"
    fi
}

# The committed pin itself must satisfy the URL policy and digest format.
grep -Eq '^APPIMAGETOOL_SHA256=[0-9a-f]{64}$' "$LOCK" || fail "committed appimagetool pin is malformed"
grep -Eq '^APPIMAGE_RUNTIME_SHA256=[0-9a-f]{64}$' "$LOCK" || fail "committed runtime pin is malformed"
if grep -Eiq '/(latest|continuous)/' "$LOCK"; then
    fail "committed pin uses a floating release"
fi

sed 's#releases/download/[^/]*/appimagetool#releases/download/continuous/appimagetool#' "$LOCK" >"$TMP/moving-url.lock"
expect_refused 'moving appimagetool URL' "$TMP/moving-url.lock" "$TMP/out1" 'not the pinned official release asset'

sed 's/^APPIMAGETOOL_VERSION=.*/APPIMAGETOOL_VERSION=latest/; s#releases/download/[^/]*/appimagetool#releases/download/latest/appimagetool#' \
    "$LOCK" >"$TMP/latest.lock"
expect_refused 'latest version' "$TMP/latest.lock" "$TMP/out2" "not 'latest'"

sed 's#https://github.com/AppImage/type2-runtime/#https://example.invalid/AppImage/type2-runtime/#' "$LOCK" >"$TMP/host.lock"
expect_refused 'third-party runtime host' "$TMP/host.lock" "$TMP/out3" 'not the pinned official release asset'

sed 's#^APPIMAGE_RUNTIME_URL=https:#APPIMAGE_RUNTIME_URL=http:#' "$LOCK" >"$TMP/http.lock"
expect_refused 'plain-HTTP runtime URL' "$TMP/http.lock" "$TMP/out4" 'not the pinned official release asset'

sed 's/^APPIMAGETOOL_SHA256=.*/APPIMAGETOOL_SHA256=not-a-digest/' "$LOCK" >"$TMP/digest.lock"
expect_refused 'malformed digest' "$TMP/digest.lock" "$TMP/out5" 'invalid appimagetool SHA256'

mkdir -p "$TMP/existing"
printf 'not the runtime\n' >"$TMP/existing/runtime-x86_64"
before="$(sha256sum -- "$TMP/existing/runtime-x86_64")"
expect_refused 'existing mismatching file' "$LOCK" "$TMP/existing" 'refusing to overwrite'
[[ "$(sha256sum -- "$TMP/existing/runtime-x86_64")" == "$before" ]] || fail "existing file was modified"
[[ "$(find "$TMP/existing" -mindepth 1 | wc -l)" -eq 1 ]] || fail "refused fetch left extra files"

printf 'fetch tooling test: all checks passed\n'
