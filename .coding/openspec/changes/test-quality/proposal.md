# Test quality and coverage: proposal (plan 518f76dc)

The user asked on 2026-11-26 for what FactoryGame did: measure coverage, review every automated test
so only useful, strong tests stay, and verify the coverage is real. Step 1 measured once
(`coverage.md`); six reviews read the tests by area and proved their verdicts with deliberate code
breaks that were reverted. This file turns the six reports into fix steps.

## Before

| | tests | line % | region % |
|---|---:|---:|---:|
| Rust workspace (root crate, mnemo-app, mnemo2-app) | ~5,550 | 90.5 | 91.0 |
| Frontend (`mnemo2/src`) | ~1,625 | 88.0 | 84.7 |

Measured at `0bb3eaaa` with the commands in `coverage.md`.

## What the reviews found

| review | area | tests | bad tests / groups | missing tests | proposed steps |
|---|---|---:|---:|---:|---:|
| A `review-mnemo2-core.md` | `src-tauri/src/mnemo2` | 1,134 | 21 | 18 | A1-A5 |
| B `review-tool.md` | `src/tool`, `src/codegraph` | 1,091 | 9 groups | 14 | B1-B12 |
| C `review-agent.md` | `src/agent`, `src/runtime`, `src/headless`, `tests/` | 981 | 11 groups | 8 | C1-C7 |
| D `review-app.md` | `src/app`, `src/provider`, `src/config`, `src/project` | 1,247 | 8 groups | ~30 | D1-D5 |
| E `review-memory-host.md` | memory, host, remote, mcp, mnemo2-app, desktop crate | 1,019 | 15 | ~25 | E1-E8 |
| F `review-frontend.md` | `mnemo2/src` | ~1,616 | 10 | ~35 | F1-F6 |

The suite is mostly sound: most tests assert behaviour, and every report found strong tests that
fail under a deliberate break. The weak tests fall into a few families:

1. **Tests that cannot fail**, proven by a break that leaves them green: `set_running_for_unknown_agent_is_noop`,
   `missing_volume_reports_none`, `show_asks_the_instance_to_show_its_window`, three memory
   "does not error" tests, `frame_rejects_bad_shape` (passes on the wrong rule), the ipc_bridge serde
   round-trips, and the store-exports pin.
2. **Rejection tests that only check `is_err()` / `!success`** (src/tool): they prove a guard fired,
   not which one, so a wrong recovery message for the agent goes unnoticed.
3. **Timing**: fixed sleeps and short poll budgets in the team, runtime, mcp_server, context, setup
   and jobs tests — the class that flaked the checks repeatedly this month — plus two port/pid reuse
   races found during this plan (`closed_port` in mnemo2-app, `exited_process_id` in `src/app/worktrees.rs`).
4. **Pins**: whole prompt/tool/notice texts, CSS pixel values, config defaults, constructor echoes.
5. **Round-trip-only wire tests** that cannot see a field rename (wire envelope, host events, memory
   enum strings, phase3 evidence).
6. **Real gaps**: `src/mcp/http.rs` 21 %, `src/headless/codegraph_api.rs` 28 %, `memory_api.rs` 47 %,
   `provider/vision.rs` 49 %, the OpenAI stream pump 52 %, the mnemo2-mcp hook dispatch 63 %,
   `memory_maintenance.rs` 27 %, `specs_settings.rs` 72 %, and six frontend pages with no test of
   their own (`SpecsPage` alone has 165 uncovered lines).

Left as is, on purpose: the WebView2 pane and Tauri setup in `browser.rs`/`mod.rs` (platform glue);
`lead_open` unless a seam exists (residual risk); the `#[ignore]`d Chromium suite (run it in a
browser-capable job instead); benches (`repo_index_timing`, `measure_cosine_scan`) are benches, not
tests.

## Fix steps

The 43 proposed steps are grouped into 18 worker steps with disjoint files, in plan 35da667e ("Test quality fixes from the six area reviews"); the step numbers below are that plan's. Each step's worker reads
the named review sections; the review is the spec, and this table only sets ownership.

| step | from | owns |
|---|---|---|
| 1 | A1 | `src-tauri/src/mnemo2/team/tests.rs` |
| 2 | A2, A3 | `src-tauri/src/mnemo2/mcp_server.rs` (tests), `src-tauri/src/mnemo2/runtime/tests.rs` |
| 3 | A4 | `src-tauri/src/mnemo2/{ipc,memory_maintenance,phase3,ui_log,instances}.rs` (tests) |
| 4 | A5 | `src-tauri/src/mnemo2/specs_settings.rs`, `team/proof.rs`, `team/proving.rs` (tests) |
| 5 | B1, B2, B5 | `src/tool/agent/{file_edit,file_write,sandbox,write_review_report,read_files}.rs` (tests) |
| 6 | B3, B4, B6, B7, B12 | `src/tool/agent/image_tools/tools.rs`, `shell.rs`, `jobs.rs`, `src/tool/error_message.rs`, `git_read.rs`, `git_diff.rs`, `edit_ops.rs` (tests) |
| 7 | B8-B11 | `src/tool/agent/image_tools/zoom.rs`, `find_code.rs`, `read_cache.rs`, `search_read.rs`, `src/tool/mod.rs`, `src/codegraph/extract.rs` (tests) |
| 8 | C1, C2, C6 | `tests/integration/ipc_bridge.rs`, `src/runtime/{agent,mod,channels}.rs` (tests) |
| 9 | C3, C4 | `src/agent/context.rs`, `src/headless/setup.rs`, `src/agent/factory.rs`, `src/agent/tests.rs` |
| 10 | C5, C7 | `src/headless/{memory_api,codegraph_api}.rs`, `src/agent/workflow_handle.rs`, `src/agent/turn.rs` (new test module) |
| 11 | D1 | `src/provider/{vision,anthropic,models}.rs`, `src/provider/openai/{stream,tests}.rs` |
| 12 | D2-D5 + worktrees flake | `src/provider/{mod,trace}.rs`, `src/config/{endpoints,general,keys,settings_dto}.rs`, `src/project/git_ops.rs`, `src/app/{plan_board,policy_factory,worktrees}.rs`, `src/app/openspec/capability_spec.rs` (tests) |
| 13 | E1, E2 | `src/memory/{types,schema,tests,transcript_index,embedder}.rs`, `src/remote/wire.rs` (tests) |
| 14 | E3-E6 | `src/mcp/{http,stdio}.rs`, `src-tauri/mnemo2-app/src/mnemo2_mcp.rs`, `src-tauri/mnemo2-app/src/mnemo2_mcp/{testutil,http,instance_tests,serve_tests}.rs`, new `src-tauri/mnemo2-app/tests/mcp_cli_e2e.rs` |
| 15 | E7, E8 | `src/host/{disk,laya,embed_download,index_progress,brain,notifier}.rs`, `src-tauri/src/{webview_udf,watchdog}.rs`, `src/webview_args.rs` (tests) |
| 16 | F1-F3 | `lib/store.exports.test.ts`, `components/{WorkerRow,ModelsPage,BacklogSection,Toast,Composer}.test.ts`, `lib/{workerComposer,workerHosts}.test.ts` |
| 17 | F4, F6 | `lib/{runtime,diffLines,browserEngine,claudeCode,teamEngine,projectEngine}.test.ts`, `lib/store.{,teamSync.,host.,board.,workbenchWidth.}test.ts` |
| 18 | F5 | new `components/{SpecsPage,McpPage,FindingsPanel,TraceResponse,PlansView}.test.ts`, `components/SafetyPage.test.ts` |
| 19 | — | re-measure coverage, "After the fixes" section in `coverage.md` |
| — | — | integration check by the lead after every fix step |

`lib/workerHosts.test.ts` is in step 16 only (F2 and F4 both named it; F4's age cases move to step 16).

## Targets

Each step names its expected coverage change in its review. The overall targets, checked by step 19:

- Rust workspace line coverage ≥ 91.5 %; `src/mcp/http.rs` ≥ 80 %, `src/headless/codegraph_api.rs` ≥ 75 %,
  `src/provider/vision.rs` ≥ 80 %, `src/provider/openai/stream.rs` ≥ 75 %, `memory_maintenance.rs` ≥ 55 %.
- Frontend line coverage ≥ 90 %; `SpecsPage.svelte` ≥ 70 %, `lib/runtime.ts` = 100 %.
- Every test listed as bad in a review is fixed, deleted where the review says so, or answered in the
  step's report; every protected regression test still exists and passes.
- No fixed sleep or sub-minute poll budget remains in the tests the reviews listed.
