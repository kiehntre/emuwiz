#!/usr/bin/env bash
# Used by the "Analyze (rust)" job (owner-approved trial, 2026-12-05).
#
# For a pull request labelled release-priority, an equivalent Rust CodeQL scan of
# this exact merge commit may be running elsewhere and be uploaded to this
# repository's code scanning (see docs/ci/codeql-accelerated-scan.md). This script
# decides whether that upload can stand in for the scan this job would run.
#
# It prints use=true only when ALL of these hold; in every other case, including
# any error, it prints use=false and the job runs its own scan as usual:
#   - the commit status gitlab/codeql-accel on the pull request head is pending or
#     success (someone started an accelerated scan for this head);
#   - within the wait limit, code scanning lists a /language:rust CodeQL analysis
#     for this pull request's merge ref whose commit has the same source tree as
#     the commit checked out here, made with the same CodeQL version as main's
#     latest Rust analysis.
# The findings themselves are judged by GitHub's own "CodeQL" check, exactly as
# for a scan run here; this script never looks at, filters or accepts findings.
set -uo pipefail
repo=${GITHUB_REPOSITORY:?}; pr=${PR_NUMBER:?}; head=${PR_HEAD_SHA:?}; limit=${ACCEL_WAIT_SECONDS:-1500}
out() { echo "use=$1" >> "${GITHUB_OUTPUT:-/dev/stdout}"; echo "accelerated result: use=$1 ($2)"; exit 0; }
[[ $limit =~ ^[0-9]+$ ]] || limit=1500
grace=${ACCEL_STATUS_GRACE_SECONDS:-180}; [[ $grace =~ ^[0-9]+$ ]] || grace=180
api() { gh api -H "Accept: application/vnd.github+json" "$@"; }
state() { api "repos/$repo/commits/$head/statuses?per_page=100" --jq '[.[]|select(.context=="gitlab/codeql-accel")][0].state // "none"' 2>/dev/null || echo unknown; }
want=$(api "repos/$repo/code-scanning/analyses?ref=refs/heads/main&per_page=50" \
  --jq '[.[]|select(.category=="/language:rust" and .tool.name=="CodeQL")][0]|"\(.tool.version) \(.rules_count)"' 2>/dev/null) || out false "cannot read main's CodeQL version"
read -r want rules <<<"$want"
[[ $want =~ ^[0-9]+\.[0-9]+\.[0-9]+$ && $rules =~ ^[0-9]+$ ]] || out false "main has no Rust analysis to compare with"
tree=$(git rev-parse 'HEAD^{tree}') || out false "no checkout"
start=$(date +%s)
while :; do
  s=$(state)
  # The scan is started after the push, so its "pending" status can arrive a little after this job starts.
  if [[ $s == none ]] && (( $(date +%s) - start < grace )); then sleep 20; continue; fi
  case $s in pending|success) ;; *) out false "status gitlab/codeql-accel is $s" ;; esac
  while read -r sha ver nr; do
    [[ $sha =~ ^[0-9a-f]{40}$ && $ver == "$want" && $nr == "$rules" ]] || continue
    git cat-file -e "$sha^{commit}" 2>/dev/null || git fetch -q --depth=1 origin "$sha" 2>/dev/null || continue
    [[ $(git rev-parse "$sha^{tree}" 2>/dev/null) == "$tree" ]] && out true "analysis of $sha, same source tree, CodeQL $ver, $nr rules"
  done < <(api "repos/$repo/code-scanning/analyses?ref=refs/pull/$pr/merge&per_page=50" \
    --jq '.[]|select(.category=="/language:rust" and .tool.name=="CodeQL")|"\(.commit_sha) \(.tool.version) \(.rules_count)"' 2>/dev/null)
  (( $(date +%s) - start >= limit )) && out false "no matching result within $((limit/60)) minutes"
  sleep 60
done
