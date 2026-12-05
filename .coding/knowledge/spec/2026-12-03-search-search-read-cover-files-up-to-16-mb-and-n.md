+++
title = "search/search_read cover files up to 16 MB and name any they skip for size"
created = "2026-12-03"
evidence = "tests search_finds_token_in_file_over_size_cap (proved red without the fix), search_names_files_skipped_over_walk_ceiling, index_served_search_scans_files_over_index_cap, search_read_finds_and_windows_a_match_in_a_file_over_size_cap in src/tool/agent/search.rs / search_read.rs"
+++

`search` and `search_read` no longer use the code graph's 1 MB cap. The tree walk scans every non-ignored file up to SEARCH_WALK_MAX_FILE_BYTES (16 MB, src/tool/agent/search.rs). A file above that is named in the answer ("skipped N file(s) over 16 MB: …"), and a glob that matches only such files says so instead of "the glob matched no files". The graph and FTS index keep SEARCH_MAX_FILE_BYTES (1 MB, should_search). The index pass records the files it skips in the `cg_oversize` table (src/codegraph/schema.rs, store.rs), and the index-served query path scans exactly those (merge_oversize_scan), with no tree walk per query. search_read reads a >1 MB matched file from 20 lines before its first match. So a big source file no longer needs a git grep fallback. The finish gate's oversize containment (ReindexOutcome::matched_oversize) is unchanged. OpenSpec capability: code-search.
