#!/usr/bin/env bash
# Classify paths for the CI fast tier. Anything outside the explicit Rust
# source areas, or matching a preservation/write boundary, gets full CI.
#
#   classify-ci-changes.sh PATH...      print full | core | gui
#   classify-ci-changes.sh --self-test  run the table of cases below
#
# Two narrow, tested exceptions keep a change out of full CI without touching
# the preservation rules:
#   * crates/*/tests/*.rs: test code only; it can add or change a test, never
#     production behaviour, so it selects the crate's own tier (the filename
#     keywords below still apply, e.g. a test named *rename* stays full).
#   * crates/archivefs-gui/src/gui_v2/mods_patches.rs: navigation card text.
#     Its name matches "patch", but it is presentation only. It is classified
#     as GUI only while the file in the working tree contains no filesystem,
#     process, patch-application or write API; the moment it does, it is full.
set -euo pipefail

# Files whose NAME matches a keyword but whose CONTENT is presentation only.
presentation_only() {
  local path=$1
  case "$path" in
    crates/archivefs-gui/src/gui_v2/mods_patches.rs) ;;
    *) return 1 ;;
  esac
  [[ -f $path ]] || return 1
  # Any of these means real work happens here: keep full validation.
  if grep -qE 'std::fs|(^|[^_a-zA-Z])fs::|File::|OpenOptions|Command::new|patch_manager::|apply_|write_|remove_|rename|std::process' "$path"; then
    return 1
  fi
  return 0
}

classify() {
  local saw_gui=false saw_core=false path lower
  for path in "$@"; do
    lower=$(printf '%s' "$path" | tr '[:upper:]' '[:lower:]')

    if presentation_only "$path"; then
      saw_gui=true
      continue
    fi

    case "$lower" in
      *filesystem*|*/fs/*|*/fs.rs|*atomic*|*rename*|*install*|*repair*|*undo*|*history*|*journal*|*transaction*|*write*|*apply*|*rom*|*patch*|*mount*|*preserv*|*rollback*|*delete*|*remove*|*restore*|*cue*|*chd*|*cleanup*|*stage*|*publish*|*convert*|*extract*|*replace*|*copy*|*move*|*truncate*|*symlink*)
        echo full
        return 0
        ;;
    esac

    case "$path" in
      crates/archivefs-gui/src/*.rs|crates/archivefs-gui/src/**/*.rs|crates/archivefs-gui/tests/*.rs)
        saw_gui=true
        ;;
      crates/archivefs-core/src/*.rs|crates/archivefs-core/src/**/*.rs|crates/archivefs-core/tests/*.rs)
        saw_core=true
        ;;
      *)
        echo full
        return 0
        ;;
    esac
  done

  if [[ "$saw_gui" == true && "$saw_core" == true ]]; then
    echo full
  elif [[ "$saw_core" == true ]]; then
    echo core
  else
    echo gui
  fi
}

self_test() {
  local want got case_ fail=0 tmp
  while IFS='|' read -r want case_; do
    # shellcheck disable=SC2086
    got=$(classify $case_)
    [[ $got == "$want" ]] || { echo "self-test FAILED: [$case_] gave $got, want $want" >&2; fail=1; }
  done <<'CASES'
gui|crates/archivefs-gui/src/gui_v2/pages.rs
core|crates/archivefs-core/src/dat/mod.rs
full|crates/archivefs-gui/src/gui_v2/pages.rs crates/archivefs-core/src/dat/mod.rs
core|crates/archivefs-core/tests/save_centre_cards.rs
gui|crates/archivefs-gui/tests/ui_smoke.rs
full|crates/archivefs-core/tests/rename_apply_faults.rs
full|crates/archivefs-cli/tests/chd_fault.rs
full|crates/archivefs-core/tests/fixtures/catalogue_faults.c
full|crates/archivefs-core/src/rename_apply/mod.rs
full|crates/archivefs-core/src/patch_manager/mod.rs
full|crates/archivefs-gui/src/gui_v2/rename_by_rule.rs
full|crates/archivefs-gui/src/gui_v2/history_view.rs
full|crates/archivefs-core/src/atomic_write.rs
full|scripts/known_discoveries_from_rosetta.py
full|.github/workflows/ci.yml
full|Cargo.lock
full|docs/README.md
gui|crates/archivefs-gui/src/gui_v2/mods_patches.rs
full|crates/archivefs-gui/src/gui_v2/mods_patches.rs crates/archivefs-core/src/dat/mod.rs
CASES

  # The mods_patches exception must switch off the moment the file does real work.
  tmp=$(mktemp -d)
  mkdir -p "$tmp/crates/archivefs-gui/src/gui_v2"
  for body in 'use std::fs;' 'let _ = std::fs::write(p, b);' 'patch_manager::apply(x);' 'Command::new("x");' 'fn apply_patch() {}'; do
    printf '%s\n' "$body" > "$tmp/crates/archivefs-gui/src/gui_v2/mods_patches.rs"
    got=$(cd "$tmp" && classify crates/archivefs-gui/src/gui_v2/mods_patches.rs)
    [[ $got == full ]] || { echo "self-test FAILED: mods_patches.rs containing [$body] gave $got, want full" >&2; fail=1; }
  done
  printf '%s\n' 'card("Apply an IPS or BPS patch to a copy", "Your original file is only read.");' > "$tmp/crates/archivefs-gui/src/gui_v2/mods_patches.rs"
  got=$(cd "$tmp" && classify crates/archivefs-gui/src/gui_v2/mods_patches.rs)
  [[ $got == gui ]] || { echo "self-test FAILED: presentation-only mods_patches.rs gave $got, want gui" >&2; fail=1; }
  rm -rf "$tmp"

  ((fail == 0)) && echo "classify-ci-changes self-test passed"
  return $fail
}

if [[ ${1:-} == --self-test ]]; then self_test; exit; fi
if (($# == 0)); then
  echo "usage: $0 <changed-path>... | --self-test" >&2
  exit 2
fi
classify "$@"
