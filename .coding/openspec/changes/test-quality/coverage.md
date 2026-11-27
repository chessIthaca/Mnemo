# Coverage measurement (plan 518f76dc, step 1)

One shared measurement for the six area reviews. Nothing here is a review: it records what was
measured, with which commands, and the numbers the reviewers read.

- **Commit measured:** `0bb3eaaa` (Merge remote-tracking branch 'origin/main' into wt/mnemo),
  worktree `.worktrees/pool-1`. The only uncommitted changes in the tree during the measurement were
  `mnemo2/package.json` + `package-lock.json` (the `@vitest/coverage-v8` devDependency added by this
  step) — **no source or test file differs from the commit**.
- **Machine/toolchain:** Windows 11, 32 logical CPUs; rustc 1.99.1 (58cf8f9c6, 2026-10-13),
  cargo-llvm-cov 0.9.2, Node 24.15.0, npm 12.0.2, vitest 5.1.1, `@vitest/coverage-v8` 5.1.1.
- **Outputs:** `coverage-rust.csv` (303 rows) and `coverage-ts.csv` (170 rows), schema
  `path,lines_total,lines_covered,line_pct,regions_total,regions_covered,region_pct`, repo-relative
  forward-slash paths, sorted by path. Rust "regions" are LLVM coverage regions; the frontend has no
  region metric, so istanbul **statements** stand in for regions there.

## Commands

Rust, from the repo root:

```
cargo llvm-cov --workspace --no-fail-fast --json --summary-only --output-path target/cov/rust.json
cargo llvm-cov --workspace --ignore-run-fail --json --summary-only --output-path target/cov/rust.json
```

The first is the command the step names. It ran the whole workspace suite but **cargo-llvm-cov writes
no report when a test fails** (the run failed on one flaky test, see *Failures*), so the report the
numbers below come from was produced by the second, which the tool documents as "run all tests
regardless of failure and generate report". `--ignore-run-fail` and `--no-fail-fast` are mutually
exclusive in cargo-llvm-cov 0.9.2 (`error: --ignore-run-fail may not be used together with
--no-fail-fast`), so run 2 replaces the flag rather than adding to it; it subsumes the
continue-past-failures behaviour the step asked for. Same test set, same instrumentation.

Frontend, from `mnemo2/`:

```
npx vitest run --coverage --coverage.provider=v8 --coverage.reporter=json-summary --coverage.reportsDirectory=../target/cov/ts
```

→ `Test Files 138 passed (138)`, `Tests 1625 passed (1625)`, exit 0.

`mnemo2/vitest.config.ts` was not touched; every coverage option is on the command line.

The two JSON reports were converted with throwaway scripts in the gitignored `target/tools/`
(`coverage-csv.mjs`, `coverage-report.mjs`, `missing-source.mjs`, `missing-ts.mjs`) — not committed.
Both runs are cold-cache runs of one checkout; the workspace build compiles the root crate with
`embeddings` and `browser` on as well (src-tauri depends on it with both features), which is why
`src/browser`, `src/mcp` and the other feature trees appear in the Rust report.

## Totals per package

| Package | Files | Lines | Lines covered | Line % | Regions | Regions covered | Region % |
| --- | --- | --- | --- | --- | --- | --- | --- |
| mnemo (root crate: `src/`) | 210 | 150,052 | 139,293 | 92.8% | 239,815 | 223,639 | 93.3% |
| mnemo-app (`src-tauri/src`) | 79 | 54,733 | 46,213 | 84.4% | 88,074 | 75,071 | 85.2% |
| mnemo2-app (`src-tauri/mnemo2-app/src`) | 14 | 4,077 | 3,585 | 87.9% | 6,967 | 6,153 | 88.3% |
| mnemo2 frontend (`mnemo2/src`) | 170 | 12,317 | 10,836 | 88.0% | 20,433 | 17,311 | 84.7% |
| **Rust workspace total** | 303 | 208,862 | 189,091 | 90.5% | 334,856 | 304,863 | 91.0% |
| **Rust + frontend total** | 473 | 221,179 | 199,927 | 90.4% | 355,289 | 322,174 | 90.7% |

`tests/` (11 integration-test files) is test code and carries no row; its behaviour shows up in the
`src/` numbers it exercises.

## Totals per area

| Area | Files | Lines | Lines covered | Line % | Regions | Regions covered | Region % |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `src/tool` | 45 | 32,411 | 30,795 | 95.0% | 52,432 | 50,121 | 95.6% |
| `src/agent` | 23 | 20,239 | 19,134 | 94.5% | 28,636 | 27,350 | 95.5% |
| `src/app` | 19 | 18,207 | 17,474 | 96.0% | 32,123 | 31,017 | 96.6% |
| `src/provider` | 18 | 11,208 | 10,088 | 90.0% | 17,613 | 16,094 | 91.4% |
| `src/memory` | 23 | 12,987 | 12,082 | 93.0% | 20,845 | 19,100 | 91.6% |
| `src/config` | 8 | 7,075 | 6,691 | 94.6% | 10,858 | 10,223 | 94.2% |
| `src/runtime` | 5 | 8,461 | 8,072 | 95.4% | 12,574 | 12,084 | 96.1% |
| `src/codegraph` | 7 | 7,049 | 6,627 | 94.0% | 13,168 | 12,287 | 93.3% |
| `src/host` | 16 | 7,686 | 6,479 | 84.3% | 12,402 | 10,393 | 83.8% |
| `src/remote` | 11 | 9,505 | 8,575 | 90.2% | 14,909 | 13,429 | 90.1% |
| `src/headless` | 11 | 6,068 | 5,249 | 86.5% | 9,146 | 8,097 | 88.5% |
| `src/project` | 4 | 1,738 | 1,583 | 91.1% | 3,176 | 2,955 | 93.0% |
| other `src` (`src/*.rs`, `src/browser`, `src/mcp`, `src/openspec`, `src/safety_rules`) | 20 | 7,418 | 6,444 | 86.9% | 11,933 | 10,489 | 87.9% |
| `src-tauri/src/mnemo2` subfolders (`team`; `runtime/` holds only test modules) | 28 | 21,103 | 18,564 | 88.0% | 32,520 | 28,456 | 87.5% |
| `src-tauri/src/mnemo2` root files (48 modules, `mcp_server.rs` … ) | 48 | 32,777 | 27,059 | 82.6% | 54,255 | 45,678 | 84.2% |
| other `src-tauri/src` (`lib.rs`, `main.rs`, `watchdog.rs`) | 3 | 853 | 590 | 69.2% | 1,299 | 937 | 72.1% |
| `src-tauri/mnemo2-app` | 14 | 4,077 | 3,585 | 87.9% | 6,967 | 6,153 | 88.3% |
| `mnemo2/src/lib` | 89 | 4,953 | 4,461 | 90.1% | 6,003 | 5,249 | 87.4% |
| `mnemo2/src/components` | 80 | 7,338 | 6,349 | 86.5% | 14,389 | 12,021 | 83.5% |
| other frontend (`App.svelte`) | 1 | 26 | 26 | 100.0% | 41 | 41 | 100.0% |

Areas the step lists that need a note:

- **`src-tauri/src/mnemo2` subfolders** are `team/` and `runtime/`; `runtime/` contains only
  `tests.rs` and `trace_tests.rs` (test modules, no measured source), so the row is `team/`'s numbers.
- **`mnemo2/src/lib`** aggregates the `lib/` tree including its `store/` subfolder (89 files).
- The low-level gaps to look at first are `src-tauri/src/mnemo2` root files (82.6%), other
  `src-tauri/src` (69.2%), `src/host` (84.3%) and `src/headless` (86.5%) — each review should open
  its own under-60% files in the CSV.

## 40 largest non-test source files (by line count)

| # | File | Lines | Lines covered | Line % | Regions | Region % |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | `src/runtime/agent.rs` | 6957 | 6655 | 95.7% | 10429 | 96.2% |
| 2 | `src/app/tool/workflow/plan.rs` | 4296 | 4239 | 98.7% | 6863 | 99.3% |
| 3 | `src-tauri/src/mnemo2/mcp_server.rs` | 4252 | 4115 | 96.8% | 7693 | 97.1% |
| 4 | `src/agent/turn.rs` | 3697 | 3135 | 84.8% | 4158 | 86.2% |
| 5 | `src/tool/agent/search.rs` | 2975 | 2874 | 96.6% | 4770 | 96.9% |
| 6 | `src/agent/context.rs` | 2882 | 2772 | 96.2% | 4575 | 96.1% |
| 7 | `src/app/plan_board.rs` | 2832 | 2712 | 95.8% | 4969 | 95.9% |
| 8 | `src/agent/factory.rs` | 2724 | 2645 | 97.1% | 3485 | 97.4% |
| 9 | `src/host/laya.rs` | 2498 | 2014 | 80.6% | 4248 | 79.9% |
| 10 | `src/tool/agent/file_edit.rs` | 2493 | 2413 | 96.8% | 4200 | 98.0% |
| 11 | `src/tool/memory/mod.rs` | 2349 | 2317 | 98.6% | 3611 | 98.7% |
| 12 | `src/provider/anthropic.rs` | 2344 | 1993 | 85.0% | 3480 | 87.6% |
| 13 | `src/codegraph/mod.rs` | 2282 | 2088 | 91.5% | 4120 | 92.8% |
| 14 | `src/provider/trace.rs` | 2270 | 2234 | 98.4% | 4430 | 98.8% |
| 15 | `src/memory/mod.rs` | 2211 | 2017 | 91.2% | 3708 | 85.4% |
| 16 | `src/remote/node.rs` | 2135 | 1981 | 92.8% | 3278 | 91.5% |
| 17 | `src/tool/mod.rs` | 2128 | 2026 | 95.2% | 3511 | 95.9% |
| 18 | `src-tauri/src/mnemo2/team/remote.rs` | 2091 | 1908 | 91.2% | 3117 | 90.3% |
| 19 | `src/tool/agent/shell.rs` | 2081 | 2012 | 96.7% | 3367 | 97.3% |
| 20 | `src/app/worktrees.rs` | 2039 | 1900 | 93.2% | 3291 | 92.6% |
| 21 | `src/headless/setup.rs` | 2033 | 1721 | 84.7% | 3105 | 86.2% |
| 22 | `src/app/workflow/mod.rs` | 2017 | 1968 | 97.6% | 4230 | 97.4% |
| 23 | `src/codegraph/extract.rs` | 2006 | 1853 | 92.4% | 3741 | 92.4% |
| 24 | `src/remote/link.rs` | 1978 | 1798 | 90.9% | 3031 | 91.8% |
| 25 | `src-tauri/src/mnemo2/trace_view.rs` | 1913 | 1640 | 85.7% | 3096 | 86.4% |
| 26 | `src/config/endpoints.rs` | 1763 | 1748 | 99.1% | 2615 | 98.4% |
| 27 | `src/agent/dispatch.rs` | 1741 | 1625 | 93.3% | 2591 | 95.9% |
| 28 | `src/agent/loop_impl.rs` | 1712 | 1651 | 96.4% | 2234 | 96.2% |
| 29 | `src/codegraph/store.rs` | 1626 | 1582 | 97.3% | 3131 | 91.8% |
| 30 | `src/headless/session.rs` | 1623 | 1536 | 94.6% | 2554 | 96.2% |
| 31 | `src-tauri/src/mnemo2/team/proof.rs` | 1596 | 1274 | 79.8% | 2568 | 81.4% |
| 32 | `src/app/backlog.rs` | 1525 | 1474 | 96.7% | 3446 | 97.9% |
| 33 | `src/tool/agent/edit_ops.rs` | 1520 | 1435 | 94.4% | 2455 | 94.9% |
| 34 | `src/config/mod.rs` | 1508 | 1385 | 91.8% | 2568 | 91.0% |
| 35 | `src-tauri/src/mnemo2/ipc.rs` | 1500 | 315 | 21.0% | 2219 | 24.3% |
| 36 | `src-tauri/src/mnemo2/runtime.rs` | 1459 | 1164 | 79.8% | 2156 | 78.1% |
| 37 | `src/tool/agent/read_files.rs` | 1459 | 1439 | 98.6% | 2656 | 98.6% |
| 38 | `src-tauri/src/mnemo2/specs_settings.rs` | 1457 | 1048 | 71.9% | 2572 | 76.6% |
| 39 | `src-tauri/src/mnemo2/team/lead_tools.rs` | 1446 | 1292 | 89.3% | 2502 | 88.7% |
| 40 | `src/memory/consolidation.rs` | 1399 | 1354 | 96.8% | 2066 | 97.0% |

Largest 40 of the 473 measured files, Rust and frontend mixed, by `lines_total`. The four large files
under 80% (`ipc.rs` 21.0%, `specs_settings.rs` 71.9%, `runtime.rs` 79.8%, `team/proof.rs` 79.8%) plus
`host/laya.rs` (80.6%) are where the biggest single-file gaps sit.

## Failures under coverage instrumentation

**One test failed** during the measured runs:

- `http::tests::a_refused_connection_is_a_connect_error` — package `mnemo2-app`, bin target
  `mnemo2-mcp`, `src-tauri/mnemo2-app/src/mnemo2_mcp/http.rs`. Failed in run 1 (the step's command)
  with `bad response (unexpected status line "POST /health HTTP/1.1")`.
  **Rerun alone: it passes.** `cargo llvm-cov --no-report -p mnemo2-app --bin mnemo2-mcp --
  a_refused_connection_is_a_connect_error` → `test result: ok. 1 passed; 0 failed` in 2.06 s (a second
  identical run: 2.05 s). It also passed in run 2.
- Cause, from the code: the test asks `testutil::closed_port()` for a free port, which binds port 0,
  records the port and **drops the listener**, then expects `ECONNREFUSED`. Under a full parallel run
  the ephemeral port is handed straight back out, so another test's `FakeServer` can be listening
  there by the time the request is sent — the status line it reads back is its own request. That is a
  race in the test, not in `post`; it belongs on the area-review list for `mnemo2-app`
  (`testutil::closed_port` is shared, so any test using it has the same exposure).

No other test failed in either run (run 2 ran the same targets; the one failure above passed).

## Why the CSVs have the rows they have

Rust: 343 `.rs` files exist under `src/`, `src-tauri/src/`, `src-tauri/mnemo2-app/` and `tests/`;
303 rows are measured. The 40 without a row, all test code or code with no executable lines:

- 11 `tests/*.rs` integration files and 3 `src-tauri/mnemo2-app/tests/*.rs` e2e files — test code;
- 4 `src-tauri/mnemo2-app/src/mnemo2_mcp/*_tests.rs` and 9 test modules (`src/agent/tests.rs`,
  `src/memory/tests.rs`, `src/memory/indexer/tests/*.rs`, `src/provider/openai/tests.rs`,
  `src-tauri/src/mnemo2/runtime/{tests,trace_tests}.rs`, `src-tauri/src/mnemo2/team/tests.rs`) — test
  code, ~2.65 MB of it; cargo-llvm-cov reports no coverage mapping for them;
- 3 non-library files (`src-tauri/mnemo2-app/build.rs`, the two `examples/*.rs` eval harnesses);
- 10 module files with no executable line (`src-tauri/src/lib.rs`, `src/{agent,app/openspec,host,
  openspec,project}/mod.rs`, `src/app/{scaffold.rs,tool/mod.rs,tool/workflow/mod.rs}`,
  `src/headless/external_policy.rs` — `pub mod` / `pub use` re-exports only), so there is nothing to
  cover.

Frontend: 173 non-test source files in `mnemo2/src` (320 files minus 147 `*.test.ts` and
`mnemo2/src/test/` helpers); 170 rows. The three without a row are never imported by a test —
`mnemo2/src/main.ts`, `mnemo2/src/preview/main.ts` (vite entry points) and `mnemo2/src/vite-env.d.ts`
(type declarations). `mnemo2/package.json` also shows up in vitest's summary and was dropped as
non-source.
