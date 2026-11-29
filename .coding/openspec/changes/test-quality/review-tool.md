# Review B — `src/tool/**` and `src/codegraph/**` (plan 518f76dc, step 3)

Reviewed at `0249fbb8` (the `wt/mnemo` tip when this step was dispatched) in `.worktrees/pool-2`.
The coverage numbers are step 1's measurement (`0bb3eaaa`, [`coverage.md`](coverage.md),
[`coverage-rust.csv`](coverage-rust.csv)); the per-function attribution comes from a read-only
`cargo llvm-cov report --json` over that same profdata (no test run, no re-instrumentation).
This step changes no code: the only file it writes is this one.

Area size: **52 non-test source files, 1,091 `#[test]`/`#[tokio::test]` functions**
(45 files / 962 tests in `src/tool/`, 7 files / 129 tests in `src/codegraph/`).
The suites are green on the reviewed tip:

- `cargo test -p mnemo --lib tool::` → **1162 passed, 0 failed** (26.3 s)
- `cargo test -p mnemo --lib codegraph::` → **130 passed, 1 ignored, 0 failed** (4.9 s)

(The filter counts exceed the static count because `codegraph::` also selects
`tool::agent::codegraph::*`; every failure mode below was reproduced by name.)

## 1. Coverage of the area

| unit | files | lines | regions |
| --- | --- | --- | --- |
| `src/tool/**` | 45 | 30,795 / 32,411 = **95.01 %** | 50,121 / 52,432 = **95.59 %** |
| `src/codegraph/**` | 7 | 6,627 / 7,049 = **94.01 %** | 12,287 / 13,168 = **93.31 %** |
| whole area | 52 | 37,422 / 39,460 = **94.84 %** | 62,408 / 65,600 = **95.13 %** |

**No core-logic file in this area is under 60 % line coverage**, so the plan's "under 60 %" bucket
is empty here. Nothing in the area is a coverage hole in the usual sense; the real content of this
area's gap is below, file by file. Note that llvm-cov counts **test bodies that never ran**
(`#[ignore]`d) as uncovered lines, which inflates two files (`find_code.rs`, `codegraph/mod.rs`);
the numbers below separate that out.

| file | lines | regions | gap that matters (non-test code) |
| --- | --- | --- | --- |
| `src/tool/agent/find_code.rs` | 536/779 = 68.81 % | 938/1316 = 71.28 % | 185 non-test lines: `find_code_eval` (122, `#[ignore]`d eval harness), `measure_cosine_scan` (22, `#[ignore]`d bench), `parse_output_line` (11, untested), `rank` (6), `clip` (4) |
| `src/tool/agent/git_read.rs` | 127/184 = 69.02 % | 175/245 = 71.43 % | all 57 lines are the three read tools' static descriptors: `schema` (23), `name`/`category`/`safety` (27), `run_git_read` (4) |
| `src/tool/agent/image_tools/zoom.rs` | 405/502 = 80.68 % | 587/722 = 81.30 % | `zoom_loop` (65 lines of bounded-zoom control flow), `analyze_with_zoom` (6), `crop_and_describe` (5), `parse_region` (4), `crop_vote` (2) |
| `src/tool/agent/read_cache.rs` | 114/140 = 81.43 % | 196/207 = 94.69 % | `is_signature_line` (8), `Default::default` (3) |
| `src/tool/agent/git_diff.rs` | 40/48 = 83.33 % | 66/75 = 88.00 % | `schema` (6), `run_git` (2) |
| `src/tool/agent/list_models.rs` | 77/92 = 83.70 % | 119/129 = 92.25 % | 1 non-test line (`execute:85`); the other 14 uncovered lines are the test module's own helpers (`resolve` 114–117, `build_turn_provider` 125–126) and one untaken branch in a test — not product behaviour |
| `src/tool/agent/sandbox.rs` | 768/850 = 90.35 % | 1653/1748 = 94.57 % | `validate_for_write` (12), `normalize_path` (5), `new` (4), `validate` (4), `validate_dir_creation` (2) |
| `src/tool/error_message.rs` | 323/356 = 90.73 % | 610/684 = 89.18 % | `received_keys` (8), `actual_word` (8), `type_word` (7), `sanitize_arguments_error` (4), `byte_offset` (4) |
| `src/tool/agent/file_append.rs` | 284/314 = 90.45 % | 489/526 = 92.97 % | `schema` (13), `execute` (4), `name`/`category`/`safety` (9) |
| `src/tool/agent/search_read.rs` | 810/885 = 91.53 % | 1356/1454 = 93.26 % | `execute` (56 — the auto-read failure branches), `build_index_output` (4) |
| `src/codegraph/mod.rs` | 2088/2282 = 91.50 % | 3823/4120 = 92.79 % | mostly the ignored `repo_index_timing`/`symbol_embed_measurement_on_this_repo` benches |
| `src/codegraph/extract.rs` | 1853/2006 = 92.37 % | 3456/3741 = 92.38 % | `visit_php` (23), `use_leaf_names` (22), `visit_c` (13), `visit_rust` (10), `visit_csharp` (10) |
| `src/tool/agent/edit_ops.rs` | 1435/1520 = 94.41 % | 2330/2455 = 94.91 % | `rust_brace_deficit` (18), `near_miss_excerpt` (9), `apply_ops` (9), `op_label` (3), `fuzzy_find` (3) |
| `src/tool/agent/jobs.rs` | 1100/1164 = 94.50 % | 1629/1729 = 94.22 % | `never_auto_for` (7), `heavy_slots` (5), `filtered_tail` (5), `run_job` (5), `start` (4) |
| `src/tool/mod.rs` | 2026/2128 = 95.21 % | 3368/3511 = 95.93 % | `split_key_shape_error` (7), `sanitize_stringified_nulls` (5), `repair_stringified_sequences` (5), `array_string_property` (5) |
| `src/tool/agent/search.rs` | 2874/2975 = 96.61 % | 4623/4770 = 96.92 % | `execute` (29), `lf_normalized` (12), `expand_braces` (8), `try_index_alternation` (7) |
| `src/tool/agent/shell.rs` | 2012/2081 = 96.68 % | 3276/3367 = 97.30 % | only 14 non-test lines (`run_command` 8, `measures_check` 2) |
| `src/tool/agent/file_edit.rs` | 2413/2493 = 96.79 % | 4115/4200 = 97.98 % | `prepare_for_approval` (9), `validate_ops` (7), `execute` (7), `prepare_edit_append` (6) |
| `src/tool/agent/write_review_report.rs` | 686/707 = 97.03 % | 848/874 = 97.03 % | `resolve_under_reviews` (13 — the path-escape guard), `provenance_line` (2) |
| `src/codegraph/query.rs` | 519/528 = 98.30 % | 1113/1127 = 98.76 % | — |
| `src/codegraph/store.rs` | 1582/1626 = 97.29 % | 2875/3131 = 91.82 % | — |
| `src/tool/memory/mod.rs` | 98.6 % | — | `repair_by_id` (6), `reindex` (5) |

The two files a reader would flag first (`find_code`, `git_read`) are **not** untested behaviour:
`find_code`'s gap is 144 lines of `#[ignore]`d eval/bench harness plus `parse_output_line`; `git_read`
builds three descriptors whose values no test reads. Both are fixable cheaply (steps B7, B9).

## 2. Bad tests, ranked by harm

No test in the area is vacuous in the strict sense (no tautology, no assert-free test in the default
build, no mock-only test). What the sweep did find is a family of **`is_err()`-only tests**: they
prove *that* a guard fired, never *which* guard. That matters here because every one of these
messages is what the agent reads to recover, so a wrong reason is a product defect the tests would
not catch. Two of them are proven in §6 by a break that leaves them green while a sibling test goes
red.

| # | test | criterion it fails | fix |
| --- | --- | --- | --- |
| 1 | `src/tool/agent/file_edit.rs::prepare_edit_old_not_found_error` | only `is_err()`; cannot tell the miss error from any other error | assert the recovery text (`old_string not found in file`) plus the drift mark; proven in §6 |
| 2 | `src/tool/agent/file_edit.rs::prepare_edit_identical_strings_error` | only `is_err()` | assert the "identical" reason, or merge into `no_op_edit_rejected_early_with_clear_message` (which already pins the execute-level text) |
| 3 | `src/tool/agent/file_edit.rs::prepare_edit_lines_start_past_end_of_file_errors`, `prepare_edit_lines_empty_file_errors`, `prepare_edit_lines_no_change_errors`, `regex_no_match_errors`, `fuzzy_no_match_errors`, `fuzzy_identical_normalized_errors` | same family: six tests, six distinct user-facing reasons, zero reasons asserted | one table-driven test that pairs each rejection with a phrase that must appear (keeps the six cases, adds the identity) |
| 4 | `src/tool/agent/sandbox.rs::rejects_absolute_path_outside_root`, `rejects_nonexistent_parent` | only `is_err()`, while the sibling `rejects_path_traversal` matches `Error::PathOutsideRoot` — same guard, two strengths | match the error variant/message in both; proven in §6 |
| 5 | `src/tool/agent/file_edit.rs::path_traversal_rejected`, `file_write.rs::path_traversal_rejected`, `read_files.rs::path_traversal_rejected` | assert only `!success`; contrast `write_review_report.rs::rejects_path_traversal`, which asserts the message *and* that nothing was written | assert the sandbox reason and, where cheap, that no file outside the root exists |
| 6 | `src/tool/agent/image_tools/tools.rs::all_seven_tool_names_and_meta` | too broad: 7 tools × 4 fields (name, category, safety, schema.name) in one macro-driven test; a failure identifies an expression, not a guarantee | keep the guard (these values are routing/approval behaviour) but table-drive per tool with the tool name in the message |
| 7 | `src/tool/agent/shell.rs::parses_purpose_field` | asserts only `success`; nothing observes the parsed purpose, so the test cannot distinguish "parsed" from "ignored" | assert that a non-string `purpose` is rejected (the real parse behaviour); if `purpose` is UI-only and documented so, keep the test as a smoke check with that comment |
| 8 | `src/tool/agent/write_review_report.rs::accepts_findings_verdict_line` | asserts only `success`; the verdict text is what the reviewer later depends on | assert `data["path"]` (the sibling success test already does) and re-read the written report to prove the verdict line landed |
| 9 | `src/tool/agent/jobs.rs::dropping_the_registry_kills_running_jobs` | time-dependent: a fixed 900 ms wait then a 700 ms "file stopped growing" window also passes when the heartbeat tick is simply slower than the window under load | assert the child pid is dead (the shell tool has `assert_eventually_dead`); keep the file-quiet check as a secondary signal |

Not bad, though automation flagged them (recorded so the fix steps do not touch them):

- `src/tool/error_message.rs::missing_field_names_the_parameter` and its four siblings pin whole
  user-facing sentences. That is the module's behaviour (the exact text the model reads) and the pin
  is the guard — keep, only broaden to `contains` if the wording churns.
- `file_edit.rs::emission_artifact_validation_allows_legit_content`, `sandbox.rs::refuse_if_protected_allows_normal`
  are `is_ok()`-only **by design**: the behaviour is permissiveness. Keep.
- `image_tools/tools.rs` and `pattern.rs` `MockDescriber`/stub-embedder tests drive the real
  `execute` path; they test the tool, not the mock.

What the brief asked me to watch for, and what I found:

- **Tool schema/description pins: none.** No assertion in the area compares a whole tool description,
  prompt or skill text; the only full-text pins are the error sentences above. `src/tool/mod.rs`
  tests pin *membership* (`names.contains("skill_start")`), which is behaviour.
- **Shell/slot timing: clean.** `second_heavy_command_waits_for_the_slot`,
  `slot_wait_is_not_counted_as_silence`, `background_child_holding_the_pipes_does_not_hang_the_call`
  wait on events with generous bounds and assert the announced wait line and the ordering, not elapsed
  time. The one exception is finding #9 (`jobs.rs`).
- **Search ranking fixtures: justified.** `find_code.rs::cosine_orders_the_results_with_a_stub_embedder`
  and `name_match_scores_exact_containment_and_overlap` assert a rank *because* ranking is the
  behaviour, with a stub embedder and a 2-file fixture. `search`/`search_read` rank/engine tests
  assert engine notes and hit content, not an arbitrary order.
- **`search_read.rs`'s near-duplicate test names are not duplicates.** `search_read` carries its own
  walk + index rendering (`execute` is 56 uncovered lines of its own logic), so
  `literal_search_works`, `multi_line_pattern_matches_crlf_file`, `invalid_regex_falls_back_to_literal`
  exercise a second implementation, not the same one twice. Keep both.
- **Measurement benches counted as tests.** `find_code.rs::measure_cosine_scan` and
  `codegraph/mod.rs::repo_index_timing` are `#[ignore]`d and assert nothing (§6 proves it). They are
  benches, not tests: keep them, but document them as benches (or move them behind a `bench` module)
  so the suite count and the coverage percentage stop carrying them.
  `find_code.rs::find_code_eval` is the same shape but is a real eval harness (≥25 questions) —
  keep as is.

## 3. Missing behaviour tests

Ordered by the risk the gap leaves. Names are proposals; each must go through the public API
where one exists.

1. `sandbox_validate_for_write_rejects_the_git_dir` — `validate_for_write` (12 uncovered lines) is the
   **write** half of the `.git` control-plane guard; only `validate` is proven today.
2. `sandbox_normalize_path_collapses_dot_and_dotdot` — `normalize_path` (5) is what makes traversal
   detection correct; a regression there silently widens the sandbox.
3. `write_review_report_resolves_under_the_reviews_dir_only` — `resolve_under_reviews` (13) is an
   escape guard with no test; the tool's `rejects_*` tests cover the argument shape, not the resolver.
4. `git_read_schema_names_every_read_op` / `git_read_tool_metadata_is_stable` — the 57-line descriptor
   gap in `git_read.rs`: an op missing from the schema enum is a real defect the model hits.
5. `error_message_received_keys_caps_the_list` and `error_message_type_word_covers_every_serde_type` —
   `received_keys` (8) and `type_word` (7) decide the "unknown field"/type messages;
   `actual_word` (8) is the boolean/actual-value half of a test that already pins the other half.
6. `find_code_rank_ignores_a_cross_model_vector` — `cosine_term`'s width guard (returns 0.0 for
   mismatched dims) is only touched by the ignored bench; prove it through `rank`.
7. `find_code_parse_output_line_keeps_symbol_and_line_range` — `parse_output_line` (11) parses the
   eval CLI output and has no test.
8. `zoom_loop_stops_at_the_crop_budget` — `zoom_loop` (65 lines) is bounded-zoom control flow: the
   stop condition and the crop budget are unproven, which is exactly where an infinite loop hides.
9. `read_cache_signature_line_recognises_each_definition_form` — `is_signature_line` (8) decides what
   the outline keeps.
10. `jobs_never_auto_compacts_a_running_job` — `never_auto_for` (7) is the safety rule for automatic
    compaction.
11. `search_read_reports_an_unreadable_file_without_dropping_the_hits` — `search_read::execute`'s
    error branch (part of its 56) must degrade, not fail the search.
12. `codegraph_extract_php_recognises_namespaces_and_uses`, `codegraph_extract_use_leaf_names_handles_braced_and_aliased_uses`,
    `codegraph_extract_c_records_functions_and_calls` — the three largest per-language gaps in
    `extract.rs` (`visit_php` 23, `use_leaf_names` 22, `visit_c` 13).
13. `edit_ops_near_miss_excerpt_stops_at_the_cap` — `near_miss_excerpt` (9) + `rust_brace_deficit` (18)
    feed the retry text; only the excerpt path has a test (`miss_with_near_miss_serves_numbered_excerpt_and_receipt`).
14. `tool_mod_sanitize_stringified_nulls_repairs_sequences` — `sanitize_stringified_nulls` (5) and
    `repair_stringified_sequences` (5) repair model-supplied arguments; a repair that stops working
    turns into a hard tool error for the model.

## 4. Protected tests found in the area, and how to strengthen without losing the guard

35 test names in the area match a `## Regression test` entry in `.coding/plans/*.md`. Reviewed the
ones whose guard is load-bearing; **none should be deleted or weakened**.

- `sandbox.rs::protected_git_control_plane` — strong, and proven in §6 (neutering the `.git` check
  turns it red). Keep exactly as is.
- `file_edit.rs::append_empty_new_string_ensures_final_newline` — strong (byte-exact asserts on the
  ensure-final-newline affordance). Keep.
- `file_edit.rs::drift_class_errors_carry_fresh_read_nudge` — strong (marker + reason). Slightly
  weak in isolation: it asserts the steering mark, not the miss text. Strengthening: add
  `contains("old_string not found in file")` there so finding #1 can be deleted safely.
- `shell.rs::background_child_holding_the_pipes_does_not_hang_the_call` — strong (bounds a real
  hang). Strengthening: also assert the child pid is dead after return, so the guard does not depend
  on the pipe-close signal alone.
- `shell.rs::second_heavy_command_waits_for_the_slot`, `slot_wait_is_not_counted_as_silence` —
  strong (event-based, ordering asserted). Keep; only touch if the wait wording changes.
- `file_edit.rs::first_error_line_unchanged_with_excerpt` — strong; it is the test that catches a
  reworded miss error (§6). Keep.
- `multi_edit.rs::arg_shape_rejections_carry_received_bytes_context`,
  `file_write.rs::file_write_restores_boundary_markers`,
  `tool/mod.rs::browser_tools_available_in_every_base_state`,
  `tool/mod.rs::backlog_add_visible_in_all_states`,
  `git.rs::branch_list_allowlist_accepts_show_current` — fine as guards; the two `tool/mod.rs`
  state-matrix pins are the ones most likely to churn (they enumerate the whole surface), so
  strengthening means naming the missing tool in the message, not loosening the set.

## 5. Proposed fix steps for this area

Each step owns a disjoint set of test files (no two steps touch the same file). Sizes per the plan's
scale. "Expected" is the line-coverage change for that file.

| step | files (exclusive) | content | size | expected |
| --- | --- | --- | --- | --- |
| B1 | `src/tool/agent/file_edit.rs`, `src/tool/agent/file_write.rs` | findings #1–#5: turn the `is_err()`-only rejections into message assertions (one table-driven test for the six lines/regex/fuzzy rejections); assert the sandbox reason in both `path_traversal_rejected` tests | routine | `file_edit` 96.8 % → ~97.2 %; `file_write` unchanged (97.4 %) |
| B2 | `src/tool/agent/sandbox.rs` | findings #4 + tests 1–2 (`validate_for_write`, `normalize_path`) | routine | 90.4 % → ~93 % |
| B3 | `src/tool/agent/image_tools/tools.rs` | finding #6: split the seven-tool meta test into a table with per-tool messages; no behaviour change | trivial | unchanged (96.1 %) |
| B4 | `src/tool/agent/shell.rs`, `src/tool/agent/jobs.rs` | finding #7 (`parses_purpose_field`), finding #9 (pid-death assertion instead of the quiet window), test 10 (`never_auto_for`) | routine | `jobs` 94.5 % → ~96 %; `shell` unchanged (96.7 %) |
| B5 | `src/tool/agent/write_review_report.rs` | finding #8 + test 3 (`resolve_under_reviews`) | routine | 97.0 % → ~98 % |
| B6 | `src/tool/error_message.rs` | test 5 (`received_keys`, `type_word`, `actual_word`) | routine | 90.7 % → ~96 % |
| B7 | `src/tool/agent/git_read.rs`, `src/tool/agent/git_diff.rs` | test 4: assert each read tool's op enum and its metadata (name/category/safety stay unasserted on purpose) | routine | `git_read` 69.0 % → ~82 %; `git_diff` 83.3 % → ~90 % |
| B8 | `src/tool/agent/image_tools/zoom.rs` | test 8 (`zoom_loop` stop condition + budget) | medium | 80.7 % → ~88 % |
| B9 | `src/tool/agent/find_code.rs`, `src/tool/agent/read_cache.rs` | tests 6–7, 9 (`rank` width guard, `parse_output_line`, `is_signature_line`); leave the ignored eval/bench alone | routine | `find_code` 68.8 % → ~78 % (rest is the ignored harness); `read_cache` 81.4 % → ~88 % |
| B10 | `src/codegraph/extract.rs` | tests 12 (PHP / C / use-leaf-names) | medium | 92.4 % → ~95 % |
| B11 | `src/tool/agent/search_read.rs`, `src/tool/mod.rs` | tests 11, 14 (`search_read` unreadable-file branch; stringified-null/sequence repairs) | routine | `search_read` 91.5 % → ~94 %; `tool/mod` 95.2 % → ~96.5 % |
| B12 | `src/tool/agent/edit_ops.rs` | test 13 (`near_miss_excerpt` cap, `rust_brace_deficit`) | routine | 94.4 % → ~96 % |

Not in any step, deliberately: the two benches and the eval harness (`find_code.rs`,
`codegraph/mod.rs`) are moved/documented only if the lead wants an honest test count; moving them
touches two more files, so it is listed as an optional B13 owning `src/codegraph/mod.rs` alone
(trivial, no coverage change).

## 6. Proof of strength

Every break below was applied by hand, run against the targeted test, and reverted; `git status
--porcelain` was empty afterwards (verified twice: after the last break and before committing this
report). No break was committed.

**Strong tests (must go red — all did):**

| test | deliberate break | result |
| --- | --- | --- |
| `sandbox::tests::protected_git_control_plane` (protected) | `.git` component check returns `false` | **FAILED** — as designed |
| `error_message::tests::missing_field_names_the_parameter` | reworded the sentence (kept `{field}` so it still compiles) | **FAILED** with the left/right diff |
| `pattern::tests::broken_regex_falls_back_to_literal_for_read_tools` | fallback arm disabled (`allow_fallback && false`) | **FAILED**; `broken_regex_is_actionable_error_for_edit_tools` stayed green (independent branch) |
| `codegraph::query::tests::path_finds_shortest_not_first` | (a) predecessor forced to `start` → still green (2-node path); (b) `push_front` DFS → still green (the visited-dedupe keeps the shallowest predecessor); (c) `prev.insert` moved outside the visited guard → **FAILED** (`lib.rs::app → src/…::mid_a → lib.rs::leaf`, 3 hops instead of 2) | **FAILED** on the third, i.e. the test guards exactly "the shallowest predecessor wins" |
| `edit_ops::tests::crlf_files_keep_their_style` | `detect_line_ending(content)` → `"\n"` | **FAILED** (`"a\nc\n"` vs the expected CRLF content) |
| `sandbox::tests::rejects_path_traversal` | `Error::PathOutsideRoot` → `Error::InvalidInput` in `check_inside` | **FAILED** (variant assert) |
| `file_edit::tests::first_error_line_unchanged_with_excerpt` (protected) | literal-miss wording changed | **FAILED** |

A note on the first `check_inside` attempt: my first break landed in a *different* helper (the
pre-existence normaliser), so the tests stayed green — that proved nothing and I discarded it rather
than count it. The `path_*` case needed three attempts for the same reason; only the third reached
the property the test names. Both are recorded because they are the trap a careless "break review"
falls into.

**Tests I call "cannot fail" (must stay green — they did):**

| test | break | result |
| --- | --- | --- |
| `codegraph::tests::repo_index_timing` (`#[ignore]`d bench) | `files.clear()` right after the walk | **still ok** — printed `repo index: 0 files scanned, 0 reindexed, 0 symbols, 0 edges`; it asserts nothing, it only prints (a panic is its only failure mode) |
| `find_code::tests::measure_cosine_scan` (`#[ignore]`d bench) | `cosine_term` forced to `1.0` | **no assertion to falsify.** With the break in place the bench matched **0 tests** in the default build (`0 passed; 3786 filtered out`) because it lives behind `--features embeddings`; structurally it has no `assert!` and no fallible call. Kept as a bench, not a test |

**Weakness proofs (a weak test stays green where a strong one catches the break):**

| break | weak test | strong test |
| --- | --- | --- |
| sandbox error variant changed to `InvalidInput` | `rejects_absolute_path_outside_root` and `rejects_nonexistent_parent` **stayed green** (`is_err()` only) | `rejects_path_traversal` went red |
| literal-miss wording changed to "anchor text absent from the current file" | `prepare_edit_old_not_found_error` **stayed green** | `first_error_line_unchanged_with_excerpt` went red |

**Green baseline after all reverts:** `cargo test -p mnemo --lib tool::` → 1162 passed / 0 failed;
`cargo test -p mnemo --lib codegraph::` → 130 passed, 1 ignored / 0 failed.
