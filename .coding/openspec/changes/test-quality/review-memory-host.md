# Review E — memory, host, remote, mnemo2-app and the remaining Rust tests

Plan 518f76dc, step 6. **This review changes no product or test code**: the only file it writes is
this report. Coverage numbers are step 1's shared measurement (commit `0bb3eaaa`,
`.coding/openspec/changes/test-quality/coverage-rust.csv`); the tests were read and every proof
below was run in `.worktrees/pool-5` (base `0249fbb8`) with targeted filters only —
`cargo test -p mnemo --lib --features remote -- <filters>` (the `remote` feature is a superset of
the default set, so the default modules are compiled too). No full workspace build and no
`cargo llvm-cov` was run.

**Scope — every Rust test not owned by reviews A–D:**

- `src/memory/**` (23 source files, `src/memory/tests.rs`, `src/memory/indexer/tests/*`)
- `src/host/**` (16 files), `src/remote/**` (11 files)
- `src/browser/**`, `src/mcp/**`, `src/openspec/**`, `src/safety_rules*` and the top-level
  `src/*.rs` files
- `src-tauri/mnemo2-app/**` (three bins, `src/mnemo2_mcp/**`, `tests/*.rs` e2e)
- `src-tauri/src/**` outside `mnemo2/`: `lib.rs`, `main.rs`, `watchdog.rs`, `webview_udf.rs`,
  `instance_marker.rs`

Not in this review: `src-tauri/src/mnemo2/**` (A), `src/tool` + `src/codegraph` (B),
`src/agent` + `src/runtime` + `src/headless` + `tests/` (C), `src/app` + `src/provider` +
`src/config` + `src/project` (D), `mnemo2/src` vitest (F).

**Test count:** 986 tests by the strict `#[test]` scan plus 33 attribute-parameterised tests
(`#[tokio::test(flavor = …)]`, almost all in the e2e files) = **1,019**, including the 11
mnemo2-app process e2e tests in `src-tauri/mnemo2-app/tests/`.

## 1. Coverage

Per module from `coverage-rust.csv` (line % / region %; test files and `#[ignore]`d tests are not
counted as covered):

| module | files | lines | line % | region % |
|---|---:|---:|---:|---:|
| `src/memory/**` | 23 | 12,987 | 93.0 | 91.6 |
| `src/host/**` | 16 | 7,686 | 84.3 | 83.8 |
| `src/remote/**` | 11 | 9,505 | 90.2 | 90.1 |
| `src/browser/**` | 1 | 1,249 | 62.2 | 62.6 |
| `src/mcp/**` | 5 | 1,884 | 80.8 | 82.8 |
| `src/openspec/**` | 3 | 901 | 96.3 | 96.5 |
| `src/safety_rules*` | 2 | 1,049 | 97.6 | 97.6 |
| top-level `src/*.rs` | 10 | 2,931 | 97.0 | 97.6 |
| `src-tauri/mnemo2-app/**` | 14 | 4,077 | 87.9 | 88.3 |
| `src-tauri/src/**` outside `mnemo2/` | 3 | 853 | 69.2 | 72.1 |

The area is well covered where the logic is pure. The files under 65 % are the gaps worth acting
on:

- **`src/mcp/http.rs` — 21.2 % line / 24.2 % region (48/226).** Only the SSE frame parser is
  tested (`sse_picks_the_frame_with_the_request_id`, `sse_tolerates_crlf_and_missing_trailing_blank_line`,
  `sse_joins_multi_line_data_frames`). Uncovered: `post_with` (the header-injection guard, TCP
  connect, request head/body write, the read loop, `parse`/`read_response` for a plain-JSON body
  and for EOF), `capture_session`, and **every `HttpMcpClient` trait method** (`initialize`,
  `tools_list`, `tool_call`, `request`, `notify`, `refresh_tokens`). The remote MCP transport has
  no end-to-end test at all.
- **`src-tauri/mnemo2-app/src/mnemo2_mcp.rs` — 63.4 % line / 66.8 % region (269/424).** Covered:
  `parse_hook`, `hook_for_event`, `hook_args`, `is_hook_command`, `parse_wait_args`,
  `parse_notices_mode`, `run_delegated_hook`, `usage`. Uncovered: `main` (236–315), `run_event_hook`
  (377), `run_hook` (389), `run_worktree_hook` (419), `read_stdin` (440), `print_line` /
  `print_raw` (450–460) and the `delegate_target` / `delegate_exe` / `delegate_passthrough` error
  paths (75–130). The whole "stdin JSON → hook" dispatch the Claude Code integration depends on is
  untested; the e2e suite only covers the node/remote paths.
- **`src/host/embed_download.rs` — 53.5 % line / 51.1 % region (139/260).** Covered:
  `copy_model_from` (layout + validation), the newest-model selection and the re-embed watch.
  Uncovered: `install_embedder`'s download/copy orchestration, `install_allowed`, and
  `cache_dir_progress`.
- **`src/mcp/stdio.rs` — 63.2 % line / 64.9 % region (110/174).** Two tests cover only
  `classify_routes_by_shape` and the method-not-found reply. The child-process spawn, the request
  write and the line framing on read are uncovered.
- **`src-tauri/src/watchdog.rs` — 63.9 % line / 66.7 % region (427/668).** Covered: report
  formatting, `ReportDir`, the stall classifier helpers. Uncovered: `detector_loop`,
  `thread_times_ms` / `filetime_to_ms` / `unix_millis`, `capture_thread_stack` /
  `capture_wait_chain` and the report writer —
  i.e. the code that actually captures evidence when the app hangs.
- **`src-tauri/src/webview_udf.rs` — 46.0 % line / 55.2 % region (17/37).** One test covers the
  mutex-name shape; `prepare` (stale-profile cleanup, create, reuse) is uncovered. This module is
  Windows-only by the sanctioned WebView2 exception.
- **`src/host/index_progress.rs` — 64.5 % line / 57.4 % region.** `emit`'s throttling and the
  terminal event are uncovered.
- **`src/browser/mod.rs` — 62.2 % line / 62.6 % region.** Not a missing-test problem: the real
  Chromium paths (`navigate`, screenshot, close) are `#[ignore = "integration: spawns a headless
  Chromium"]` and therefore never run under `cargo llvm-cov`. The non-ignored tests cover sweep,
  wedge recovery, profile removal and the CDP wrappers. Recommendation is to run the ignored suite
  in a browser-capable job, not to rewrite it.
- **`src-tauri/mnemo2-app/src/main.rs` — 0 % of 3 lines.** The bin entry point; exercised as a
  process, not worth a unit test.

`src/host/laya.rs` (80.6 %, called out in the step brief) is not weak: 35 tests cover the manager
lifecycle (attach, shared lease, crash replacement, monitor, stop, generation), the platform
helpers, archive extraction, SHA verification and the setup gates. The missing ~20 % is the
network install path (`ensure_uv`, the checkpoint download/install, the server install), which has
no test because it fetches from the internet.

## 2. Bad tests, ranked by harm

Every name below is a real test in this area; each was read in full. The proof column refers to
section 6.

| # | test | criterion it fails | fix |
|---|---|---|---|
| 1 | `src-tauri/mnemo2-app/src/mnemo2_mcp/testutil.rs::closed_port` — used by `http::a_refused_connection_is_a_connect_error`, `instance_tests::a_dead_entry_is_skipped_and_its_run_file_removed` and `http::header_values_cannot_inject_lines` | **flaky**: it binds port 0, drops the listener and returns the number, so the port is reserved by nothing for the rest of the test. The Rust harness runs tests in parallel threads in one process; the ephemeral allocator cycles through the range, so another test's `FakeServer` (or a `live(…)` helper) can be handed that port between the drop and the connect. Then the "refused" connect succeeds (test 1 fails) or the "dead" run file's instance answers `/health` (test 2 fails). The instance test is exposed for its whole body because `closed_port()` only feeds the run file; the port stays unreserved until the probe. | Add `reserved_closed_port()` in `testutil.rs`: a process-wide `AtomicU16` over **20000–29999**, a range outside the OS ephemeral ranges (Windows/macOS 49152–65535, Linux 32768–60999), so no `bind(…, 0)` in the suite can ever receive it; before handing it out, require `connect_fails(port)` and advance on failure (an external listener is then a loud skip, not a flake). Keep that port reserved for the test's duration (the range is not otherwise bound by the suite; the e2e suite already uses a fixed dead endpoint, `127.0.0.1:9`, at `node_e2e.rs:263`). In `header_values_cannot_inject_lines` drop `closed_port()` altogether: `post_with` rejects CR/LF at `src-tauri/mnemo2-app/src/mnemo2_mcp/http.rs:105-109`, before `connect_timeout`, so any endpoint works. List of users: only those three tests (grep `closed_port`). |
| 2 | `src/host/disk.rs::missing_volume_reports_none` | **cannot fail**: the only assertion sits inside `if free_space(missing).is_some()`, which is false on a normal machine; the test then ends without asserting anything. Proven: with `free_space` doctored to return `Some(…, 0)` for a missing volume the test still passes (section 6). | Probe first (`if missing.exists() { return; }`), then `assert!(free_space(missing).is_none())`. |
| 3 | `src/remote/wire.rs::frame_rejects_bad_shape` | **cannot fail on its claimed property**: `Frame::parse("0 aaaa {}")` is rejected by the 64-hex MAC rule, not by `seq == 0`. Proven: with `if seq == 0` disabled the test stays green (section 6). A regression allowing seq 0 with a valid MAC would ship silently. | Add `assert!(Frame::parse(&format!("0 {} {{}}", "a".repeat(64))).is_err());` (and keep the existing four cases). |
| 4 | `src/memory/tests.rs::recall_fts_special_characters_do_not_error` | **cannot fail on its claim**: all three recalls are `let _ = …unwrap()`, so only "no `Err`" is checked; an implementation that returns nothing for any query passes. Proven: with `recall` returning `Ok(vec![])` for queries containing `:`, the test still passes (section 6). | Seed a memory with the literal token `colon`, run the special-character queries, and assert the literal query still returns that memory (and that a pure-specials query is `Ok` rather than an error). |
| 5 | `src/memory/transcript_index.rs::odd_query_characters_do_not_error` | **cannot fail on its claim**: same pattern — the results are discarded; proven green with `search` forced to return empty (section 6). | After the odd-character queries, assert a plain `alpha` query still finds its seeded hit; keep the "no error" checks. |
| 6 | `src/memory/tests.rs::batch_access_empty_is_noop` | **no assertion on the no-op**: it only `unwrap()`s. Proven: with the empty path doctored to bump `access_count` on every row the test stays green (section 6). The `unwrap` does guard error-on-empty, so the test is worth keeping - it just does not prove "noop". | Write a memory, call `batch_access(&[])`, assert `access_count`/`last_accessed_at` are unchanged, and keep the error check. |
| 7 | `src/remote/wire.rs::envelope_round_trips_through_json` | **round-trip only**: symmetric serde proves the encoder and decoder agree, not that the wire format stays compatible. A renamed variant tag or field round-trips perfectly and breaks a peer. | Replace with golden JSON per variant (as `end_always_spells_out_null_error` already does) plus an unknown-`t` rejection and a missing-field rejection. |
| 8 | `src/host/notifier.rs::host_event_serde_roundtrip` | **round-trip only** across a language boundary: it asserts byte-stable re-serialisation but no exact shape; the Svelte frontend consumes these events, so a renamed field would pass here and blank the UI. | Assert the exact JSON object for one event per variant (kind + payload key names), like `end_always_spells_out_null_error`. Keep the loop for the rest. |
| 9 | `src/memory/types.rs::memory_new_defaults` and `memory_new_record_defaults` | **pins a constructor**: `tier`/`title` echo the arguments (tautologies); `strength 1.0`, `access_count 0`, `record_class Authored`, `record_type None`, `superseded_by None` are defaults nothing here depends on. The recall ranking tests already prove strength's behaviour. | Delete both; keep `assert!(!m.id.is_empty())` in one survivor if id uniqueness is the point. |
| 10 | `src/memory/types.rs::filter_builder` and `filter_superseded_and_record_type_builders` | **pins setters**: each asserts that the builder stored the value it was given. No behaviour is exercised. | Merge into one test that goes through `recall`/`list` — a filter built this way must exclude/include the right rows (the  `superseded_strongest_match_stays_hidden_by_default` family already covers the default; add the explicit-override case there and delete these). |
| 11 | `src/webview_args.rs::webview_data_dir_defaults_to_unset` | **pins a default**: asserts the process `OnceLock` is unset; no behaviour depends on it and nothing else can be asserted from a unit test. | Delete. If the primary/secondary split matters, assert that the primary path passes `None` to the webview builder (behaviour), not the static. |
| 12 | `src/memory/types.rs::tier_roundtrip` and `record_enums_roundtrip` | **round-trip of persisted strings**: `as_str()`/`from_str_opt()` agree by construction; a rename applied to both sides keeps the test green while orphaning existing database rows. | Golden the persisted strings (`"working"/"episodic"/"semantic"/"procedural"`, `"spec"/"decision"/…`), keep the `bogus → None` checks. |
| 13 | `src-tauri/mnemo2-app/src/mnemo2_mcp/serve_tests.rs::a_dropped_fake_server_stops_accepting_probe_connections` | **tests the test helper**: it creates a `FakeServer`, drops it and calls `wait_until_connect_fails`; no product code runs. (Its comment is honest about guarding the premise of the neighbouring wait test.) | Delete. The helper is exercised by every test that relies on it; if it breaks, those fail with a clearer signal than this premise test. |
| 14 | `src/memory/tests.rs::cosine_pool_ranks_5000_rows_under_200ms_in_debug` | **wall-clock** (protected — see section 4). It is best-of-5 specifically to survive load, but 200 ms on a machine with parallel agents is still an environmental assertion. | Make the budget relative: time a fixed single-row dot-product baseline in the same test and assert the 5,000-row pass stays within a small multiple of it (plus a generous absolute hang bound). Keeps the regression guard without pinning machine speed. |
| 15 | `src/memory/tests.rs::contains_ascii_ci_is_case_insensitive_and_allocation_free` | **name claims more than the test proves**: only case-insensitivity is asserted; "allocation free" is not observable in this test. | Rename to `contains_ascii_ci_is_case_insensitive`; if the allocation claim is a real invariant, assert it where it can be observed (capacity of a reused buffer) or drop the claim. |

Not in the list, deliberately: `browser::sweep_reaps_orphans_but_never_live_profiles` writes inside
`std::env::temp_dir()` with `tempdir_in`, but that is **required**: the product sweeps
`std::env::temp_dir()` for `mnemo-browser-*` profiles (`src/browser/mod.rs:540`), so a dev-tree
tempdir would test nothing. `tempfile` cleans up, the names are random, and the test is protected.
`src-tauri/src/watchdog.rs::report_dir_moves` also builds `%TEMP%` paths, but `ReportDir::new/set`
never touch the filesystem, so it breaks no rule (it is merely a trivial getter/setter test).
`node_e2e.rs` binds only `127.0.0.1`; no test in this area listens on anything but loopback.

## 3. Missing behaviour tests

Ordered by the value each adds. Names are proposed; the fix steps own the files.

**`src/mcp/http.rs` (the largest gap, 21 %)**

- `post_sends_the_bearer_token_and_body_to_loopback` — a loopback stub records the request line,
  `Authorization`, `Content-Length` and body; assert `post` returns the parsed 200 JSON.
- `read_response_parses_a_content_length_body_and_a_chunked_body` — both framings, including a
  body split across reads; assert the returned `Value`.
- `an_sse_response_returns_the_frame_with_the_request_id` — end-to-end through `read_response`,
  not just the parser.
- `capture_session_stores_the_first_session_id_and_echoes_it` — first response sets
  `Mcp-Session-Id`, the next request carries it.
- `a_401_triggers_one_token_refresh_and_retries` — proves `refresh_tokens` is called once and the
  retry succeeds (a second 401 must not loop).
- `a_non_2xx_is_a_protocol_error_carrying_status_and_body` and
  `a_truncated_or_empty_body_is_a_protocol_error` — failure paths, not panics.
- `notify_posts_a_notification_without_reading_a_reply`.
- `header_injection_is_rejected_before_connecting` — move the existing `header_values_cannot_inject_lines`
  here and assert the stub saw no connection.

**`src/mcp/stdio.rs`**

- `spawn_round_trips_one_request_and_reads_the_reply` — a child process that echoes a canned JSON
  line; assert the request framing and the parsed reply (multi-platform: the child is the test
  binary invoked through a small helper, not `sh`/`cmd`).
- `a_child_that_dies_is_a_transport_error_not_a_hang` — proves the read loop fails on EOF.

**`src-tauri/mnemo2-app/src/mnemo2_mcp.rs`** (process-level via `env!("CARGO_BIN_EXE_mnemo2-mcp")`)

- `mcp_unknown_subcommand_prints_usage_and_exits_2` — `main`'s error path.
- `mcp_hook_dispatches_each_event_name_to_its_hook` — pipe the eight `hook_event_name` JSON
  payloads into the binary and assert the output/exit code per hook; this covers `run_event_hook`,
  `run_hook`, `run_worktree_hook` and `read_stdin` in one scenario table.
- `mcp_wait_without_an_instance_exits_with_a_reachable_message` — the wait loop, not just
  `parse_wait_args`.
- `delegate_target_honours_disabled_missing_and_valid_paths` — unit test of `delegate_target`
  (the pure function); the passthrough needs a sandboxed config dir.

**`src/host/embed_download.rs`**

- `install_embedder_skips_when_the_cached_model_is_complete` — `install_allowed`/progress with a
  prepared cache dir; no network.
- `install_embedder_reports_a_copy_failure_and_leaves_no_half_installed_model` — failure path.
- `cache_dir_progress_reports_bytes_out_of_total` — pure helper.

**`src/host/laya.rs`** (the uncovered install path, without the network)

- `checkpoint_install_verifies_the_sha_before_marking_installed` — local file + a doctored digest.
- `install_uv_is_skipped_when_the_binary_already_exists` — no download.
- `a_failed_install_leaves_the_markers_unset_and_the_next_call_retries` — marker/atomicity.

**`src/host/index_progress.rs`**

- `progress_events_are_throttled_and_the_last_one_is_always_emitted` — the event stream, using a
  synthetic clock.

**`src/host/brain.rs`**

- `wire_brain_uses_the_configured_embedder_and_installs_the_recall_hook` — the wiring itself.

**`src/memory/finish_capture.rs`**

- `capture_into_an_unwritable_knowledge_dir_errors_without_leaving_a_marker` — the 70 % gap is the
  failure path.

**`src-tauri/src/webview_udf.rs`**

- `prepare_removes_a_stale_profile_for_a_dead_pid_and_keeps_a_live_one`.
- `prepare_creates_the_folder_once_and_reuses_it` — idempotency.

**`src-tauri/src/watchdog.rs`**

- `detector_fires_once_on_a_stalled_heartbeat_and_not_again` — inject a short threshold and a
  synthetic heartbeat; this is the evidence-capture path.
- `thread_times_ms_maps_a_known_sample` — the conversion helpers.

**`src/remote/memory.rs`**

- `a_hub_error_is_returned_not_swallowed` — the 84 % gap is an error path that could silently
  return "not found".

**`src/browser/mod.rs`** — no new tests: run the existing `#[ignore]`d Chromium suite in a
browser-capable job (`cargo test -p mnemo --features browser -- --ignored`); the coverage gap is
those tests not running, not a missing test.

## 4. Protected tests found in the area

Grep of `.coding/plans/*.md` yields 201 names across 220 plan records; **16** live in this area.
All 16 still exist at the base tip and were read. Fourteen look strong and need no change; two are
worth strengthening. Nothing here proposes deleting a protected test.

| protected test | file | assessment |
|---|---|---|
| `stale_record_ranks_below_fresh_of_equal_relevance` | `src/memory/tests.rs:750` | **strong** — proven: fails when the staleness penalty is forced to zero (section 6). Keep. |
| `semantic_extraction_leaves_derived_knowledge_rows_alone` | `src/memory/consolidation.rs:1481` | strong: asserts the derived rows survive extraction. Keep. |
| `fn_body_slices_crlf_source_exactly` | `src/memory/consolidation.rs:1822` | strong: byte-exact CRLF slice. Keep. |
| `durable_write_failures_log_instead_of_vanishing` | `src/memory/consolidation.rs:1843` | strong: forces a write failure and asserts the log. Keep. |
| `model_for_id_rejects_unknown` | `src/memory/embedder.rs:928` | **weak-ish**: only a negative check. A mapping regression that makes every id unknown would keep it green. Strengthen with a positive control: a known model id resolves to the model whose `id()` equals it. |
| `write_uses_the_wall_clock_even_when_a_future_dated_file_exists` | `src/memory/knowledge.rs:1480` | strong: a future-dated file must not win. Keep. |
| `stopping_the_manager_kills_the_server_tree` | `src/host/laya.rs:2623` | strong: real process tree. Keep. |
| `parent_exit_after_validation_uses_parent_snapshot` | `src/host/runtime.rs:1762` | strong. Keep. |
| `modified_delta_keeps_one_blank_line_between_requirements` | `src/openspec/delta.rs:545` | strong: exact text. Keep. |
| `parse_accepts_a_leading_byte_order_mark` | `src/openspec/spec.rs:514` | strong: parser edge. Keep. |
| `pid_alive_treats_a_zombie_as_dead` | `src/process_tree.rs:444` | strong. Keep. |
| `quit_asks_every_instance_and_waits_until_it_has_exited` | `src-tauri/mnemo2-app/src/mnemo2_mcp/quit.rs:271` | strong: every instance asked and the wait asserted. Keep. |
| `an_exited_process_held_open_is_not_alive` | `src-tauri/src/instance_marker.rs:273` | strong: the held-open-handle false positive. Keep. |
| `sweep_reaps_orphans_but_never_live_profiles` | `src/browser/mod.rs:1623` | strong; the `%TEMP%` location is required because the product sweeps `std::env::temp_dir()` (section 2). Keep unchanged. |
| `wedge_renderer_times_out_and_self_heals` | `src/browser/mod.rs:1767` | strong: real wedge + recovery. Keep. |
| `profile_removal_retries_until_a_lock_is_released` | `src/browser/mod.rs:1918` | strong; `#[cfg(windows)]` is the sanctioned WebView2 exception. Keep. |

In addition, these are protected by the second rule (a test whose name or comment cites a bug, plan
or review): `cosine_pool_ranks_5000_rows_under_200ms_in_debug` (`src/memory/tests.rs`, cites plan
d3336a8a) — see section 2 item 14; it must be **strengthened, not deleted** (relative budget).
`frame_rejects_bad_shape` and `envelope_round_trips_through_json` (`src/remote/wire.rs`) are not
plan-named but are contract tests; the section 2 fixes strengthen them.

## 5. Proposed fix steps

Each step owns a disjoint set of files, so they can run in parallel. Sizes follow the plan's
trivial/routine/medium/high scale.

- **E1 — memory test hygiene and assertions (routine).** Files: `src/memory/types.rs`,
  `src/memory/schema.rs`, `src/memory/tests.rs`, `src/memory/transcript_index.rs`,
  `src/memory/embedder.rs`. Work: items 4, 5, 6, 9, 10, 12, 14, 15; strengthen
  `schema_is_idempotent` (insert a row, re-apply, assert row and schema unchanged) and
  `migration_adds_fingerprint_columns_to_legacy_db` (insert a legacy row **before** the migration
  and assert it survives with NULL fingerprint columns); add the `model_for_id` positive control.
  Expected: no product-line change (memory stays 93.0 %); ~150 test lines removed, 8 assertions
  added, one wall-clock assertion made machine-relative.
- **E2 — remote wire contract (routine).** File: `src/remote/wire.rs`. Work: items 3 and 7 —
  seq-zero with a valid MAC, golden JSON per envelope variant, unknown-`t`/missing-field rejection.
  Expected: `remote/wire.rs` stays 84.0 % line (no product change); the two uncovered wire rules
  become guarded.
- **E3 — MCP HTTP transport tests (medium).** File: `src/mcp/http.rs`. Nine behaviour tests from
  section 3 against a loopback stub. Expected: `src/mcp/http.rs` 21.2 % → ~85 % line
  (+~140 covered lines), `src/mcp` 80.8 % → ~86 %.
- **E4 — MCP stdio transport tests (routine).** File: `src/mcp/stdio.rs`. Two tests (request
  round-trip, child death). Expected: 63.2 % → ~85 % (+~40 lines).
- **E5 — mnemo2-app CLI dispatch tests (medium).** Files:
  `src-tauri/mnemo2-app/src/mnemo2_mcp.rs`, new `src-tauri/mnemo2-app/tests/mcp_cli_e2e.rs`. Work:
  the four process-level tests from section 3 via `env!("CARGO_BIN_EXE_mnemo2-mcp")`, plus the
  `delegate_target` unit test. Expected: `mnemo2_mcp.rs` 63.4 % → ~85 % (+~90 covered lines);
  mnemo2-app 87.9 % → ~90 %.
- **E6 — deterministic `closed_port` (routine).** Files:
  `src-tauri/mnemo2-app/src/mnemo2_mcp/testutil.rs`,
  `src-tauri/mnemo2-app/src/mnemo2_mcp/http.rs`,
  `src-tauri/mnemo2-app/src/mnemo2_mcp/instance_tests.rs`,
  `src-tauri/mnemo2-app/src/mnemo2_mcp/serve_tests.rs`. Work: item 1 (`reserved_closed_port` +
  `connect_fails` precheck, drop the superfluous use in the header test) and item 13 (delete the
  harness premise test). Expected: no coverage change; removes the cross-test port race.
- **E7 — host behaviour tests (medium).** Files: `src/host/disk.rs`, `src/host/laya.rs`,
  `src/host/embed_download.rs`, `src/host/index_progress.rs`, `src/host/brain.rs`,
  `src/host/notifier.rs`. Work: items 2 and 8 plus the host tests in section 3. Expected: `host`
  84.3 % → ~88 % (`embed_download` 53.5 → ~70 %, `index_progress` 64.5 → ~90 %, `laya` 80.6 →
  ~85 % on the offline install paths).
- **E8 — desktop-crate tests (routine).** Files: `src-tauri/src/webview_udf.rs`,
  `src-tauri/src/watchdog.rs`, `src/webview_args.rs`. Work: item 11 and the webview/watchdog tests
  from section 3. Expected: `src-tauri/src` outside `mnemo2/` 69.2 % → ~75 % (`webview_udf`
  46 → ~85 %, `watchdog` 63.9 → ~72 %).

No step owns `src/browser/mod.rs`: the gap is the `#[ignore]`d Chromium suite. Run it in a
browser-capable job (`cargo test -p mnemo --features browser -- --ignored`) rather than changing
tests.

Expected after E1–E8: the area (about 43,100 product lines, currently 88.9 % line / 88.3 % region)
moves to roughly **90.3 % line / 89.8 % region**, with the increase concentrated in `mcp/http.rs`,
`mnemo2-app/mnemo2_mcp.rs`, `host/embed_download.rs` and the desktop crate.

## 6. Proof of strength

Method: one deliberate break in product code, one **targeted** run, then the break reverted. Every
break and every revert was made with the file tools; after the last revert `git status --short`
shows only this untracked report. Commands used (the `remote` feature is a superset of the default
set, so the default modules were compiled as well):

- `cargo test -p mnemo --lib --features remote -- <test filters>` (root crate)
- `cargo test -p mnemo2-app --bin mnemo2-mcp -- <test filters>` (app crate, one build)

No full workspace build and no `cargo llvm-cov` was run. `#[ignore]` tests (the Chromium suite and
`remote_embedder_matches_in_process_vectors`) were not run, by design.

### Strong tests — the break must make them fail

| test | deliberate break | result |
|---|---|---|
| `memory::tests::stale_record_ranks_below_fresh_of_equal_relevance` | force the staleness penalty to zero (`if true \|\| timeless \|\| …`) | **FAILED**: `assertion left == right failed: the fresh record must outrank the stale one of equal relevance` (got `"stale review digest"`, wanted `"fresh pipeline note"`) |
| `remote::wire::tests::end_always_spells_out_null_error` | `Envelope::end` forced `err: Some(RemoteError::cancelled())` even when the argument is `None` | **FAILED**: left `{"t":"end","id":4,"err":{"code":"cancelled",…}}`, right `{"t":"end","id":4,"err":null}` |
| `mcp::http::tests::sse_picks_the_frame_with_the_request_id` | make the frame predicate accept any id (`… == Some(id) \|\| true`) | **FAILED** (listed in the failures; the id-9 request returned the id-1 frame) |
| `memory::schema::tests::fresh_db_has_record_columns_and_indexes` | remove `idx_memories_record_class` from `apply_schema` | **FAILED**: `missing index idx_memories_record_class` |
| `remote::wire::tests::frame_round_trips_and_keeps_json_spaces` | `Frame::encode` uses two spaces between the parts (`{}  {} {}`) | **FAILED**: `frame is not "<seq> <mac> <json>"` — run summary `4 passed; 1 failed` |
| `mnemo2_mcp::http::tests::a_refused_connection_is_a_connect_error` | map the TCP connect error to `HttpError::Protocol` instead of `HttpError::Connect` | **FAILED**: `bad response (No connection could be made because the target machine actively refused it. (os error 10061))` |
| `mnemo2_mcp::instance::tests::a_dead_entry_is_skipped_and_its_run_file_removed` | same connect-error break | **FAILED**: `the stale run file should be removed` — run summary `0 passed; 2 failed` |

The last two also show why item 1 matters: both tests *classify a refused connect*, so the
`closed_port` race can make them fail for an unrelated test's server.

### The cannot-fail test — the break must leave it green

| test | break | result |
|---|---|---|
| `host::disk::tests::missing_volume_reports_none` | `free_space` returns `Some((label, 0))` for a missing volume instead of `None` | **PASSED** — the only assertion is inside the `if` the break makes true, and the test asserts nothing otherwise. `missing_volume_reports_none` cannot detect the regression it names. |

### Tests with no assertion on behaviour — the breaks must leave them green

One run, four breaks: (a) `batch_access(&[])` bumps `access_count` on every row before returning
`Ok`; (b) transcript `search` returns `Ok(vec![])` for every query; (c) `recall` returns
`Ok(vec![])` when the query contains `:`; (d) the two-space wire encode from above, as the
negative control.

| test | break | result |
|---|---|---|
| `memory::tests::batch_access_empty_is_noop` | (a) | **PASSED** |
| `memory::transcript_index::tests::odd_query_characters_do_not_error` | (b) | **PASSED** |
| `memory::tests::recall_fts_special_characters_do_not_error` | (c) | **PASSED** |
| `remote::wire::tests::frame_round_trips_and_keeps_json_spaces` (control) | (d) | **FAILED** — run summary `4 passed; 1 failed` |

### The surprise in the strong run

`remote::wire::tests::frame_rejects_bad_shape` **PASSED** while the `seq == 0` check was disabled
(the strong-run summary was `1 passed; 4 failed`, and this was the one pass). Its
`Frame::parse("0 aaaa {}")` case is rejected by the 64-hex MAC rule before the sequence rule, so
disabling the sequence rule is invisible. It is listed as item 3 in section 2 with the fix
(a valid 64-hex MAC plus seq 0).

**Conclusion.** Seven tests in this area demonstrably fail when the behaviour they claim to guard
is broken (five root-crate, two app-crate), one test demonstrably cannot fail, and three more pass
with the very behaviour they name broken. That matches the ranked findings in section 2 and
justifies the E1–E8 fixes.
