# Accelerated Rust CodeQL scan for release-priority pull requests (trial)

Owner-approved trial, 2026-12-05. Nothing here changes a merge rule.

The Rust CodeQL analysis takes about 50 minutes on a GitHub-hosted runner. For a
pull request labelled `release-priority`, a maintainer may start the same analysis
(same CodeQL version, same query suite) of the pull request's exact merge commit on
a larger runner elsewhere and upload the findings to this repository's code
scanning under `/language:rust`.

What stays the same:

- `Analyze (rust)` is still a required check, and GitHub's `CodeQL` check still
  judges the findings. An uploaded scan that contains a new alert blocks the merge
  exactly as a scan run here would.
- Every push to `main` is still scanned here in full.

What the job does differently on a labelled pull request:

- If the commit status `gitlab/codeql-accel` on the pull request head is `pending`
  or `success`, the job waits up to 25 minutes for an uploaded analysis whose commit
  has the same source tree as its own checkout and the same CodeQL version as
  main's latest Rust analysis. If one arrives, the job finishes without scanning.
- In every other case (no status, an `error` or `failure` status, a different
  tree or version, a timeout, any API error) the job runs its own scan.

`scripts/codeql-accelerated-result.sh` holds that decision. To end the trial,
revert the commit that added it and remove the label.

## What this trusts (owner decision 2026-12-05)

Without this route, `Analyze (rust)` can only pass through a scan run by GitHub
Actions. With it, for a labelled pull request, the check can also pass when a
commit status and a findings upload exist for the exact merge commit. Whoever
holds a credential that can post commit statuses and upload code-scanning
results could therefore satisfy it without a genuine scan. The owner accepted
that for release-priority pull requests on these conditions:

- the result must be for the same source tree, the same CodeQL version and the
  same number of rules as `main`'s own latest Rust scan (the rule count is a
  completeness check, not proof that a scan was genuine);
- every push to `main` is still scanned natively, and that scan must pass before
  anything is installed;
- any doubt or error falls back to the native scan.

The label must be on the pull request before the push that should use the route:
adding the label does not start a run.

The job waits up to three minutes for the `gitlab/codeql-accel` status to appear,
because the outside scan can only be started once the push exists. With no status
after that, the native scan runs.

Not yet proven (#771, closed unmerged): a deliberate `rust/cleartext-logging`
finding, scanned on GitLab and uploaded, was accepted by GitHub for the pull
request's merge ref and the alert was open there. The required `CodeQL` check was
red when first looked at after the upload, but its state before the upload was not
recorded, its check run is stamped half an hour before the upload, and the native
scan also ran on that pull request. That an uploaded finding alone blocks the merge
through this route is therefore unproven. This route must not be merged without a
controlled test that records the check and the merge state before and after the
upload, with no native scan involved.
