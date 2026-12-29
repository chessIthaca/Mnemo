## Decisions

- 2026-12-29: no spec impact: phase3.rs is listed under review-findings for its review-edit helpers; this plan changes only the bookkeeping commit in it, which merge-gate specifies and the delta above covers. No review or finding behaviour changes.

## Interfaces

- 2026-12-29: `Git::commit_paths(&self, root: &Path, message: &str, paths: &[&str]) -> GitResult<String>` in `src/project/git_seam.rs`: step 1 adds it, step 2 only calls it. FakeGit records it and injects failures under the name `commit_paths`.
