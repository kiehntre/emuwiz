#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)"
REPO_ROOT="$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd -P)"
OUTPUT_DIR="$REPO_ROOT/target/release-artifacts"
TARGET_DIR="${CARGO_TARGET_DIR:-$REPO_ROOT/target}"

usage() {
    cat <<'EOF'
Usage: scripts/build-release.sh [--output-dir DIR] [--target-dir DIR]

Build the canonical EmuWiz Linux release:
  emuwiz-<version>-linux-<arch>.tar.xz

The extracted archive supports both ./bin/emuwiz direct-run and ./install.sh
for a per-user installation. No system-wide installer is added here. The
archive always carries SBOM/, including the third-party licence texts.
EOF
}

while (($#)); do
    case "$1" in
        --output-dir) (($# >= 2)) || { echo "--output-dir requires a directory" >&2; exit 1; }; OUTPUT_DIR=$2; shift 2 ;;
        --target-dir) (($# >= 2)) || { echo "--target-dir requires a directory" >&2; exit 1; }; TARGET_DIR=$2; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 1 ;;
    esac
done

git -C "$REPO_ROOT" diff --quiet
git -C "$REPO_ROOT" diff --cached --quiet

if [[ "$OUTPUT_DIR" != /* ]]; then OUTPUT_DIR="$PWD/$OUTPUT_DIR"; fi
if [[ "$TARGET_DIR" != /* ]]; then TARGET_DIR="$PWD/$TARGET_DIR"; fi
mkdir -p "$OUTPUT_DIR" "$TARGET_DIR"
TARGET_DIR="$(CDPATH= cd -- "$TARGET_DIR" && pwd -P)"
export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git -C "$REPO_ROOT" log -1 --format=%ct)}"
export LC_ALL=C TZ=UTC

# Rust panic locations and include!-generated bindings retain absolute paths,
# even in release builds. Preserve caller flags; encoded flags also support
# build roots containing spaces. More-specific mappings must come last.
if [[ ! -v CARGO_ENCODED_RUSTFLAGS ]]; then
    read -r -a rust_flags <<< "${RUSTFLAGS:-}"
    printf -v CARGO_ENCODED_RUSTFLAGS '%s\x1f' "${rust_flags[@]}"
    CARGO_ENCODED_RUSTFLAGS=${CARGO_ENCODED_RUSTFLAGS%$'\x1f'}
fi
for mapping in \
    "${HOME:?}=/build/home" \
    "${CARGO_HOME:-$HOME/.cargo}=/build/cargo" \
    "${RUSTUP_HOME:-$HOME/.rustup}=/build/rustup" \
    "$REPO_ROOT=/build/source" \
    "$TARGET_DIR=/build/target"; do
    CARGO_ENCODED_RUSTFLAGS+="${CARGO_ENCODED_RUSTFLAGS:+$'\x1f'}--remap-path-prefix=$mapping"
done
# rustc's default release build runs thin LTO across a crate's own codegen
# units. LLVM then renames each promoted private symbol with a ".llvm.<number>"
# suffix taken from a hash of the module, and that number can differ between
# two independent builds of identical source. The program's code and data are
# identical; only .strtab (and the build-id derived from it) changes, which
# fails the release comparison for no behavioural reason (seen 2026-12-07: one
# module, 989 symbols, #786/#791 CI). Turning thin-local LTO off removes the
# renaming, so symbol names stay (the Ouroboros boundary check reads them) and
# every byte is still compared. Only release packaging is affected.
CARGO_ENCODED_RUSTFLAGS+="${CARGO_ENCODED_RUSTFLAGS:+$'\x1f'}-Clto=off"
export CARGO_ENCODED_RUSTFLAGS

(
    cd "$REPO_ROOT"
    # The SBOM covers every locked package, including ones only built for other
    # platforms (bitflags 1.3.2 is macOS/Redox-only). A Linux build never
    # downloads those, so without this fetch their published declarations and
    # reviewed licence evidence would depend on whatever the Cargo cache held.
    cargo fetch --locked
    CARGO_TARGET_DIR="$TARGET_DIR" cargo build --workspace --release --locked
)

# Third-party licence texts ship in every release archive: the SBOM bundle is
# generated offline from Cargo.lock and is required by the packager.
SBOM_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/emuwiz-release-sbom.XXXXXX")"
trap 'rm -rf -- "$SBOM_ROOT"' EXIT
"$SCRIPT_DIR/release/generate-sbom.sh" --source-root "$REPO_ROOT" --output-dir "$SBOM_ROOT/SBOM"

SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git -C "$REPO_ROOT" log -1 --format=%ct)}" \
    "$SCRIPT_DIR/release/package-release.sh" \
      --target-dir "$TARGET_DIR" \
      --source-root "$REPO_ROOT" \
      --output-root "$OUTPUT_DIR" \
      --sbom-dir "$SBOM_ROOT/SBOM" --require-sbom \
      --archive --reproducible --require-clean
