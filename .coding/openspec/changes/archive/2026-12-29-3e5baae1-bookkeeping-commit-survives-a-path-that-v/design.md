## Decisions

- 2026-12-29: no spec impact: src-tauri/src/mnemo2/phase3.rs is governed by review-findings, but only its lead bookkeeping commit changes; how reviews are recorded and findings tracked is untouched. The changed behaviour is specified by the merge-gate delta.
- 2026-12-29: spec drift d1 waived: No contradiction: the quoted rule is about the lead branch and the aborted merge, so nothing of the worker stays on it. An untracked bookkeeping temp file is not on the branch and was already tolerated in the lead checkout before this change.
