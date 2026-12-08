#!/usr/bin/env bash
# Fail-closed check for the lean Rust CodeQL suite (.github/codeql/rust-lean.qls).
#   codeql-lean-gate.sh <codeql> <lean.qls> <default-suite>   check the real selection
#   codeql-lean-gate.sh --self-test                          prove the gate rejects bad selections
# Passes only if (1) the lean suite is not empty, (2) it selects every alert-kind
# (problem / path-problem) query of the default suite, and (3) every default-suite query it
# drops is a statistics query (kind diagnostic, metric or table). Anything else exits 1.
set -euo pipefail

kind_of() { grep -m1 -oE '@kind[[:space:]]+[a-z-]+' "$1" | awk '{print $2}'; }

# check_sets DEFAULT_LIST LEAN_LIST: both are files of query paths, one per line.
check_sets() {
  local def=$1 lean=$2 q kind bad=0
  [[ -s $lean ]] || { echo "lean selection is empty" >&2; return 1; }
  while IFS= read -r q; do
    if ! grep -qxF -- "$q" "$lean"; then
      kind=$(kind_of "$q" || true)
      case "$kind" in
        diagnostic|metric|table) ;;
        *) echo "lean suite drops a non-statistics query ($kind): $q" >&2; bad=1 ;;
      esac
    fi
  done < "$def"
  while IFS= read -r q; do
    grep -qxF -- "$q" "$def" || { echo "lean suite adds a query the default suite lacks: $q" >&2; bad=1; }
  done < "$lean"
  return "$bad"
}

if [[ ${1:-} == --self-test ]]; then
  t=$(mktemp -d); trap 'rm -rf "$t"' EXIT
  mk() { printf '// x\n/**\n * @kind %s\n */\n' "$2" > "$t/$1.ql"; echo "$t/$1.ql"; }
  sec=$(mk sec path-problem); prob=$(mk prob problem); diag=$(mk diag diagnostic); met=$(mk met metric)
  printf '%s\n' "$sec" "$prob" "$diag" "$met" | sort > "$t/def"
  printf '%s\n' "$sec" "$prob" | sort > "$t/ok";        check_sets "$t/def" "$t/ok" 2>/dev/null || { echo "self-test: good selection rejected"; exit 1; }
  printf '%s\n' "$sec" | sort > "$t/dropsalert";        ! check_sets "$t/def" "$t/dropsalert" 2>/dev/null || { echo "self-test: dropped alert query accepted"; exit 1; }
  : > "$t/empty";                                       ! check_sets "$t/def" "$t/empty" 2>/dev/null || { echo "self-test: empty selection accepted"; exit 1; }
  printf '%s\n' "$sec" "$prob" "$t/extra.ql" | sort > "$t/adds"; ! check_sets "$t/def" "$t/adds" 2>/dev/null || { echo "self-test: added query accepted"; exit 1; }
  echo "codeql-lean-gate self-test passed"; exit 0
fi

codeql=$1 lean_suite=$2 default_suite=$3
tmp=$(mktemp -d); trap 'rm -rf "$tmp"' EXIT
"$codeql" resolve queries "$default_suite" | sort > "$tmp/def"
"$codeql" resolve queries "$lean_suite"    | sort > "$tmp/lean"
echo "default suite: $(wc -l < "$tmp/def") queries; lean suite: $(wc -l < "$tmp/lean") queries"
check_sets "$tmp/def" "$tmp/lean"
echo "lean gate passed: every alert query kept, only statistics queries dropped"
