+++
title = "knowledge records carry sources and a write commit; the check pass flags gone sources and code changed since"
created = "2026-12-07"
evidence = "The tests a_gone_test_source_is_reported, files_changed_since_writing_are_counted, an_unchanged_head_reuses_the_cached_result and a_git_failure_reports_nothing_gone in src/memory/health.rs, and memory_write_records_sources_and_commit in src/memory/knowledge.rs."
+++

Knowledge files' TOML front matter has optional `sources` and `commit`.
- `sources` is a list of `commit:<sha>`, `test:<name>`, `file:<path>[:line]`, `plan:<id>`, `review:<path>` or `transcript:<worker>#<seq>`, validated by knowledge::validate_sources. Unknown forms are refused and duplicates are dropped.
- `commit` is HEAD, stamped at write time by knowledge::head_commit (git rev-parse with a 5 s timeout).
- memory_write, memory_supersede and memory_update take `sources`. Update keeps the commit and replaces the sources only when they are given.
- Sources live in the front matter and never make a record plan-scoped.

The memory check pass (src/memory/health.rs check_sources):
- commit: is checked with `git rev-parse --verify --quiet <sha>^{commit}`, not cat-file -e: cat-file exits 128 for both a missing object and a broken repo, so a git failure could look like a gone commit.
- test: is checked with `git grep -q -w -F` excluding `.coding`, so a record's own front matter cannot vouch for its test.
- file:, plan: and review: are checked on disk every pass, uncached.
- transcript: is never checked.
- Changed since written is `rev-list --count <commit>..HEAD` over the file: sources plus the body citations.
- A git failure reports nothing gone and is not cached.
- Git answers are cached in .health-state.json `sources`, keyed by (commit, HEAD, joined sources).

Stamps:
- `sources_gone` and `changed_since` go on the derived row's data (never the file) and are carried through reconcile by keep_moved_paths, together with moved_paths.
- HEALTH.md has a section for each.
- memory_search hits and browse lines end with `[sources gone: …]` and `[changed since written: N commits to …]`, with at most 5 entries.
