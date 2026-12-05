A large source file is searched by `search` and `search_read` (both engines: tree walk and the FTS index path), or, above a hard ceiling that must stay, named in the answer as skipped instead of producing a silent miss.

WHY: the lead rule says every Claude session and worker uses Mnemo's `search` instead of grep. A search that silently misses the repo's largest test file (src-tauri/src/mnemo2/team/tests.rs, 29k lines) breaks that rule; three duplicate HOW records already tell agents to fall back to git grep.

ROOT CAUSE: `SEARCH_MAX_FILE_BYTES = 1_000_000` in src/tool/agent/search.rs (~line 168). `should_search` drops any file over it; `descend` (the walk behind `walk_searchable`, ~line 395-432) calls `should_search`, so the file never enters the walk's file list — hence both "no matches" and "the glob matched no files" (that message is built at search.rs ~2120 and search_read.rs ~531). The same constant also caps the code-graph indexer (src/codegraph/walk.rs:244 uses `should_search`; src/codegraph/mod.rs:1476), so the FTS content index that serves literal queries never holds the file either.

DECISIONS:
- Split the concerns: the code graph / FTS indexer keeps its 1 MB cap (parsing huge files is costly and the finish gate already treats oversize containment as evidence — `ReindexOutcome::matched_oversize`, plan 8f1e3a8c). The search walk gets its own, much larger ceiling (e.g. a new `SEARCH_WALK_MAX_FILE_BYTES` around 16 MB; anything larger is likely a bundle/data file) and scans files line by line (BufReader / streaming) instead of loading whole when that is needed for memory.
- Any file the walk skips for size (above the new ceiling) MUST be named in the answer: a note like "skipped N file(s) over X MB: a, b, …" (cap the list). A glob that matched only such files must say that instead of "the glob matched no files".
- The index-served path must not reintroduce the silent miss: when the FTS index answers a query, files over the index cap that match the glob (and would be searched by the walk) must still be scanned or the query must fall back to the walk. Worker chooses the cheapest correct mechanism (e.g. the index pass records the oversize source paths it skipped, and search scans those too); it must not walk the whole tree on every indexed query.
- `search_read` reads matched files with per-file caps already; a large matched file is read in its capped window around the matches, never fully dumped.
- Keep `should_search_ignoring_size` semantics for the finish gate unchanged.

RELATED BUG 3f0ed9d9 (bug plans cannot close when the regression test lives in a file over 1 MB): same root constant, but already fixed by plan 8f1e3a8c through the finish gate's oversize-containment evidence; this plan must not regress it (keep `matched_oversize`).

REGRESSION TEST: `search_finds_token_in_file_over_size_cap` in src/tool/agent/search.rs's test module: a temp dir with a source file above 1 MB (the old cap) containing a unique token; `search` for the token (literal and regex, with no glob and with a glob naming the file) must return the match. Fails today: answers no matches / "the glob matched no files". Add a second test `search_names_files_skipped_over_walk_ceiling` proving a file above the new ceiling is named as skipped (use a test-overridable ceiling, not a real 16 MB file). The existing assertion at search.rs ~2175 ("search skips files over 1 MB") changes accordingly.

VERIFY: cargo test -p mnemo search (the lib crate at repo root; see .coding/checks.toml for the exact commands), cargo clippy, cargo fmt --check.
