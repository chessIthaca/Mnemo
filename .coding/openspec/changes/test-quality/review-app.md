# Review D — src/app, src/provider, src/config, src/project (plan 518f76dc, step 5)

Read-only review: no product or test code changed. Scope is every test in the four folders —
**1,247 tests** (`#[test]` + `#[tokio::test]`) in 39 files. Coverage numbers come from
`coverage-rust.csv` (step 1, measured at `0bb3eaaa`); test names were taken from the source, not
from line numbers. Every **existing** test name cited in §2, §4 and §6 exists (`git grep`); the
names in §3 are proposed and marked as such.

## 1. Coverage of the area

| Module | Files | Lines | Line % | Regions | Region % |
|---|---:|---:|---:|---:|---:|
| `src/app/**` | 19 | 18,207 | 96.0 | 26,564 | 96.6 |
| `src/provider/**` | 18 | 11,208 | 90.0 | 16,489 | 91.4 |
| `src/config/**` | 8 | 7,075 | 94.6 | 9,930 | 94.2 |
| `src/project/**` | 4 | 1,738 | 91.1 | 2,509 | 91.8 |

Files under 60% line coverage (core logic only; `src/app/mod.rs` at 0.00% is 8 lines of `mod`
re-exports, not logic):

- **`src/provider/vision.rs` — 48.8% line / 50.9% region (211 lines).** The four tests cover only
  `build_request_json` and URL normalisation. `VisionClient::describe_image` and
  `describe_images` — the HTTP POST, auth header, status mapping, JSON parse and error text —
  are the uncovered code (~108 lines). This is the file the Settings → Vision picker depends on.
- **`src/provider/openai/stream.rs` — 52.0% line / 52.9% region (442 lines).** `pump_sse_stream`
  is the uncovered majority. Untested branches that matter: per-chunk read timeout, the
  repetition-guard abort and its flag, the missing-`finish` fallback, the usage overlay ordering,
  and the think-filter applied end to end. Helper-level tests exist in `openai/tests.rs`
  (`apply_stream_guard_*`, `detect_repetition_*`, `find_boundary_cutoff`), but the pump that wires
  them together is not exercised.

Core-logic files above 60% whose gaps still matter:

- `src/provider/models.rs` — 76.7% / 77.2%. Every parse-shape test exists; the three fetchers
  (`fetch_models_by_kind`, `fetch_models_anthropic`, `fetch_models_with_vision`) and their HTTP
  error handling are the gap.
- `src/provider/anthropic.rs` — 85.0% / 87.6%. Request building and SSE parsing are thoroughly
  tested; the `complete_with_context` / `spawn_stream` HTTP paths (status errors, retry-after
  cooldown, malformed stream) are not.
- `src/config/settings_dto.rs` — 80.25% / 79.5%. `validate_and_apply_settings_patch`'s validation
  branches other than the machine and routing ones are the gap: summarize rate, trace budgets,
  memory budgets, pricing, model/endpoint references.
- `src/project/git_ops.rs` — 88.1% / 90.8%. `content_tree`, `with_restore_warning` (a restore that
  itself fails after a partial carry), and the checkout-failure warning path.
- `src/app/policy_factory.rs` — 84.6% / **77.2% region**, and no dedicated tests: its behaviour is
  only exercised indirectly through agent tests. `src/app/openspec/capability_spec.rs` — 75.0%;
  its non-`NotFound` IO-error branch is uncovered.
- `src/provider/openai/limits.rs` (85.7%), `src/provider/sse_util.rs` (83.0%), `src/config/mod.rs`
  (91.8%) — smaller gaps, mostly arithmetic/rollback branches.

## 2. Bad tests, ranked by harm

No provider test asserts a canned HTTP body back: the loopback fake-server tests assert
parsed request fields and emitted `LlmEvent`s, which is the behaviour. The bad-test clusters are
in config pins and one time-dependent app test.

1. **`src/app/plan_board.rs::amended_knowledge_clears_the_close_nudge` — time-dependent.**
   Two fixed sleeps (20 ms, 50 ms) whose own comment admits they step past Windows' ~15.6 ms
   file-mtime tick. The test's point is that an amended knowledge record clears the close nudge;
   it should not depend on a filesystem clock. *Fix:* set distinct mtimes explicitly with
   `std::fs::File::set_times` on the knowledge file and the plan file, delete both sleeps.
   *Harm: medium* — deterministic on NTFS today, but exactly the fixed-sleep class the plan bans,
   and it will fail on a volume with coarser timestamps.
2. **`src/config/endpoints.rs::default_names_and_definitions_match_the_design_verbatim` —
   whole-text pin.** Asserts the exact five tier-definition strings, which are prompt text the
   lead model reads to classify risk. Per the plan, a key-phrase assertion is fine; pinning the
   whole text is not: the test fails on any copy-edit while covering no behaviour. *Fix:* assert
   per tier the discriminating rule phrases (`trivial`: "rename"/"one file"; `standard`:
   "existing behaviour"/"tests"; `high`: "shared contract"/"concurrency"/"persistence";
   `escalate`: fresh work is not chosen; `bug_fixing`: "regression test"), plus names and order;
   keep the full text in the docs/spec it is copied from. *Harm: medium* — blocks intended
   wording changes and doubles the edit.
3. **`src/config/general.rs::laya_round_trips` — duplicate.**
   `laya_section_is_omitted_while_default_and_written_once_touched` already parses a non-default
   `[general.laya]`, serialises, reparses and asserts the omitted-when-default / written-once
   contract. `laya_round_trips` repeats parse→serialise→parse on the same flag with no new
   assertion. *Fix:* delete; move any unique field assertion into the surviving test.
   *Harm: low.*
4. **`src/config/general.rs::bundled_embedding_model_round_trips` — duplicate.**
   `bundled_embedding_model_hash_sentinel_round_trips` drives the same serde path with the
   behaviour-bearing sentinel value; the plain model value adds nothing. *Fix:* delete, keep the
   sentinel test (it guards the opt-out semantics). *Harm: low.*
5. **`src/config/general.rs` default pins — `memory_section_defaults_when_absent`,
   `trace_section_defaults`, `vision_model_defaults_none`, `embedding_model_defaults_none`,
   `bundled_embedding_model_defaults_to_minilm`, `laya_defaults_to_disabled`.** They assert
   compiled-in defaults; the numeric ones (half-life 20 days, trace caps 5/10/50) are tuning
   values no behaviour test depends on. Some defaults do have compatibility meaning (laya off,
   vision none, bundled MiniLM, memory enabled). *Fix:* keep one table-driven
   `defaults_are_the_documented_back_compat_values` with only the migration-relevant values;
   drop the numeric knobs, because the clamp/round-trip tests already prove behaviour.
   *Harm: low* — one tuning change breaks several tests at once.
6. **`src/provider/mod.rs::toolcall_new_sets_defaults` (with `message_user_text_sets_defaults`)
   — constructor pin.** Asserts that `new` copies its arguments into fields and that
   `provider_meta` is `None`. The copy is guaranteed by the signature; no behaviour depends on
   the echo. *Fix:* merge into `view_derives_from_openai_raw` and keep only the meaningful
   default (`provider_meta: None` → no origin in the view). *Harm: low.*
7. **`src/config/keys.rs::restrict_permissions_is_idempotent` — only-unwrap.** Calls the
   restrictor twice and unwraps both times; it never asserts the resulting ACL/mode, so a
   restrictor that silently does nothing passes. *Fix:* after the first call assert the file's
   permissions actually deny the write (state assertion), then call again and assert the state is
   unchanged. *Harm: low*, but the test name claims a guarantee it does not check.
8. **`src/config/general.rs::embedding_model_round_trips`,
   `trace_section_parses_and_round_trips`, `laya_auto_typing_defaults_off_and_round_trips` —
   round-trip halves subsumed by a real persistence test.** Each parse→serialise→parse a single
   non-default field; `save_round_trips_all_sections` is the persistence contract test.
   *Fix:* extend `save_round_trips_all_sections` to write a non-default value in every section,
   then delete the per-section round-trip halves, keeping any default/inertness assertion.
   *Harm: low.*

Not bad tests, checked and kept: `src/app/plan_board.rs::list_orders_open_plans_before_recently_closed_ones`
(5 ms sleep, but `closed_at_ms` comes from precise `SystemTime`, so the order is deterministic);
`src/provider/openai/tests.rs::ttft_measures_post_send_to_first_chunk` (asserts a lower bound
against a 300 ms server delay, so load only increases it); the backlog and plan-file
serde/format tests (`status_serializes_snake_case`, the `plan_file` round-trips) pin on-disk
formats users' files already contain — they guard backwards compatibility, not a data copy.

## 3. Missing behaviour tests

Proposed names (none exist yet). Each names the behaviour, not the implementation.

Provider (the largest gaps):

- `src/provider/vision.rs`: `describe_image_posts_chat_completions_and_returns_the_message_content`;
  `describe_image_maps_a_non_2xx_status_to_an_error_without_the_api_key`;
  `describe_images_keeps_input_order_and_sends_one_image_block_each`;
  `describe_image_malformed_json_is_a_readable_error`.
- `src/provider/anthropic.rs`: `complete_returns_the_assistant_text_and_sends_the_anthropic_headers`;
  `complete_401_names_the_status_and_never_echoes_the_api_key`;
  `complete_429_honours_retry_after_before_the_next_attempt`;
  `stream_error_event_mid_stream_emits_a_terminal_error`;
  `malformed_sse_data_line_is_skipped_and_the_stream_continues`.
- `src/provider/openai/stream.rs`: `pump_read_timeout_emits_a_terminal_error_and_releases_the_slot`;
  `pump_repetition_guard_stops_a_looping_stream_and_sets_the_guard_flag`;
  `pump_missing_finish_falls_back_to_a_synthetic_finish`;
  `pump_usage_overlay_pushes_once_after_the_first_chunk_and_not_after_final_usage`.
- `src/provider/models.rs`: `fetch_models_by_kind_uses_each_endpoints_wire_shape`;
  `fetch_models_anthropic_sends_x_api_key_and_version`;
  `fetch_models_non_200_is_an_error_naming_the_status`;
  `fetch_models_malformed_body_is_a_readable_error`.

Config:

- `src/config/settings_dto.rs`: `settings_patch_rejects_out_of_range_scalars` (summarize rate,
  trace caps, memory budgets, negative pricing); `settings_patch_rejects_unknown_endpoint_and_model_references`;
  `settings_patch_clear_flags_beat_present_top_level_values`;
  `settings_patch_errors_name_the_offending_field`.
- `src/config/mcp.rs` (92.5%): `mcp_server_patch_preserves_an_existing_oauth_token` — only if the
  mcp patch path is not already covered by config/mod's round-trip; verify before writing.

Project:

- `src/project/git_ops.rs`: `content_tree_changes_with_a_tracked_file_and_ignores_untracked_files`;
  `prepare_branch_reports_a_restore_failure_after_a_partial_carry`;
  `prepare_branch_checkout_failure_is_reported_with_the_git_stderr`.

App:

- `src/app/openspec/capability_spec.rs`: `read_capability_spec_reports_a_non_notfound_io_error_with_the_path`.
- `src/app/policy_factory.rs`: `policy_factory_registers_create_and_complete_step_tools`;
  `policy_factory_without_a_backlog_store_omits_backlog_add` (review finding 7, console mode);
  `team_lead_policy_blocks_spawn_agent_and_the_classic_plan_tools`.

## 4. Protected tests found in the area that look weak

31 plan-declared regression tests live in these four folders (grep of every `## Regression test`
name in `.coding/plans/*.md`). All 31 exist and are kept. Three worth strengthening without
weakening the guard:

- **`src/app/workflow/mod.rs::subagent_state_without_allowlist_fails_loudly`** — only
  `#[should_panic(expected = …)]`; no positive assertion. The guard is real (§6 proves it fails
  when the panic is replaced), but a panic from an unrelated line in `allowed_tools` would also
  satisfy it. *Strengthen:* build the violating state, `catch_unwind` the call, and assert the
  panic payload contains the invariant text and the state, leaving the `#[should_panic]` contract
  intact (or keep the attribute and add a sibling positive test for the allow-listed branch).
- **`src/provider/trace.rs::writer_never_holds_log_path_while_waiting_for_records`** — a real
  deadlock regression, but it detects the inversion by sampling 10 consecutive 5 ms polls (~50 ms
  of sustained lock hold). A descheduled writer thread on a loaded machine can hold `log_path`
  across that window while doing only a clone, producing a false inversion. *Strengthen:* signal
  "writer is waiting for records" through a channel/barrier and assert the probe can acquire
  `log_path` while the writer is blocked, instead of a wall-clock streak; keep the final
  `!inversion` assertion.
- **`src/app/tool/workflow/plan.rs::plan_tool_schemas_emit_anyof_not_oneof`** — asserts the
  schema's serialised shape by substring. It guards a provider requirement, so keep it, but make
  it assert the JSON structure (`anyOf` present, `oneOf` absent at the exact path) rather than a
  flattened string, so a nested `oneOf` cannot slip through.

The other 28 are behaviour assertions with bug citations and need no change; e.g.
`assistant_reasoning_is_not_echoed_as_an_unsigned_thinking_block`,
`mutation_does_not_clobber_external_disk_changes`, `rollback_collects_restore_failures` are among
the strongest tests in the area.

## 5. Proposed fix steps (disjoint file ownership)

| Step | Files (exclusive) | Size | Work | Expected coverage |
|---|---|---|---|---|
| D1 Provider HTTP/error behaviour | `src/provider/vision.rs`, `src/provider/anthropic.rs`, `src/provider/models.rs`, `src/provider/openai/stream.rs`, `src/provider/openai/tests.rs` | medium | Add the §3 provider tests (loopback fake servers only); no product change | vision 49→85%, models 77→92%, anthropic 85→93%, stream 52→78%, provider 90→94% |
| D2 Provider test hygiene | `src/provider/mod.rs`, `src/provider/trace.rs` | trivial | Drop the constructor-pin echo (§2.6); de-time the trace deadlock probe (§4) | unchanged (90.0%) |
| D3 Config pins, duplicates and validation | `src/config/endpoints.rs`, `src/config/general.rs`, `src/config/keys.rs`, `src/config/settings_dto.rs` | medium | Split the verbatim tier pin into key phrases (§2.2); delete §2.3/2.4/2.8 duplicates; merge default pins (§2.5); make the keys idempotence test assert state (§2.7); add §3 settings validation tests | settings_dto 80→92%; config 94.6→95.6% |
| D4 Project git behaviour | `src/project/git_ops.rs` | routine | Add the three §3 tests (real temp repos, no network) | git_ops 88→93%; project 91.1→93.2% |
| D5 App determinism and registration | `src/app/plan_board.rs`, `src/app/openspec/capability_spec.rs`, `src/app/policy_factory.rs` | routine | `File::set_times` instead of the two sleeps (§2.1); capability-spec IO-error test; policy-factory registration/blocking tests (§3) | app 96.0→96.4%; policy_factory 84.6→95% region |

No two steps share a file. None changes product code. D1 is the only step that may need new test
helpers (a reusable loopback server already exists in `openai/tests.rs`; vision/anthropic can use
the same pattern or their own local helper in-file).

## 6. Proof of strength (deliberate breaks, reverted)

Every break was a one-line (or one-arm) product change, followed by
`cargo test -p mnemo --lib <test name>`, then reverted with `file_edit`; `git status` was clean
before the report was written. No break was committed.

Strong tests (break → observed failure → revert):

1. `src/provider/openai/tests.rs::complete_retries_once_without_reasoning_effort_on_400_rejection`
   — changed the retry trigger at `src/provider/openai.rs` (`body_text.contains("reasoning_effort")`
   → `contains("reasoning_effort_never")`). Result: **FAILED** —
   “complete must succeed via the fallback retry: Provider(… HTTP 400 … Invalid
   'reasoning_effort' value …)”. Reverted, test green.
2. `src/provider/anthropic.rs::assistant_reasoning_is_not_echoed_as_an_unsigned_thinking_block`
   — inserted a fabricated `{"type":"thinking",…}` block in the synthetic-assistant branch of
   `message_to_json`. Result: **FAILED** — “no fabricated thinking block may be sent:
   [Object {"thinking": "thinking step", "type": "thinking"}, …]”. Reverted, test green.
3. `src/app/backlog.rs::save_guard_refuses_a_write_that_drops_live_pending_and_in_flight_items`
   — disabled the live-item guard (`is_live(i) && …` → `false && …`). Result: **FAILED** —
   “the save guard must refuse the write, not shrink the file” (left `"\n"`). Reverted, test green.
4. `src/project/git_ops.rs::prepare_branch_skips_when_source_outside_coding_is_dirty` — disabled
   the outside-`.coding` dirty check (`if !is_bookkeeping(&path)` → `if false && …`). Result:
   **FAILED** — `unwrap_err()` saw `Ok(Created { branch: "fix/new", base: "main", carried: 2 })`.
   Reverted, test green.
5. `src/config/mod.rs::an_external_edit_alongside_an_own_write_is_not_absorbed` — made the
   own-write matcher accept a foreign edit (`return false` → `continue` in
   `disk_changes_are_own_writes`). Result: **FAILED** — “the hand edit before the own write must
   not be absorbed”. Reverted, test green.

Zero-assertion scan (all 1,247 tests): only two tests contain no `assert` —
`src/app/workflow/mod.rs::subagent_state_without_allowlist_fails_loudly` (uses
`#[should_panic(expected = …)]`) and `src/config/keys.rs::restrict_permissions_is_idempotent`
(two `unwrap`s; listed as weak in §2.7). The first was proved non-vacuous: replacing the panic
arm with a permissive `ToolFilter::Skill(Vec::new())` made it **FAIL** with “test did not panic
as expected”; reverted, test green. **No test in the four areas is “cannot fail”** — there is no
tautological assert, no test that asserts a mock, and no negative check that runs before its
async work.
