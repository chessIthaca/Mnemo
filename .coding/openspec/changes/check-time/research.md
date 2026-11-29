# Check time: where it goes (measurements and method)

Plan `f8088ffd` (Mnemo effectiveness), step 9 — research only, no product code changes.

- **Status:** in progress — measurements running. Inventory, method, ledger
  analysis, the live-run observation and the fixture map are written; the
  (a)/(b)/(c)/(d) tables are filled from the measured runs. Every measured cargo
  command runs with `CARGO_INCREMENTAL=0` per the lead (see "Environment").
- **Date:** 2026-11-28.
- **Tip measured:** `bc378728` (`team: merge poolCache01`), checkout
  `D:\Mnemo\.worktrees\pool-6` (branch `wt/agent-checkTim`).
- **Machine:** Windows 11, 32 logical cores, 123.6 GB RAM. Project and every
  checkout live on `D:`.

## Environment and the build constraint

`D:` held **12.64 GB free** when this step started, while a warm pool `target/` is
**32–46 GB** (`debug/deps` 12.2 GB + `debug/incremental` 23.1 GB in the lead
checkout). My own pool checkout (`pool-6`) was fresh — no `target/`, no
`node_modules` — so a cold build could neither fit beside the other pools nor be
seeded from them. I briefly junctioned `target/` to `C:`; the lead vetoed that
(**build output must stay on the checkout's own drive**) and freed the rebuildable
`debug/incremental` caches of idle pools (`pool-1` 45.6→25.6, `pool-2` 38.7→17.4,
`pool-5` 36.8→14.7 GB; `D:` 12.6 → 70.4 GB free). The lead's go then fixed the
rule for every measured command: **`CARGO_INCREMENTAL=0`** on each cargo command
(keeps the target near 12 GB; incremental state does not change test-run times),
no `CARGO_TARGET_DIR`, no junction, nothing deleted; and stop-and-report if `D:`
drops below 10 GB free.

Measured under that rule: cold `cargo test --workspace --no-run` **249.5 s**
(exit 0) with `RUSTC_WRAPPER=sccache`; `target/` **7.17 GB** afterwards; `D:` 63.1
GB free. Machine load during that build: another worker's full check run in
`pool-4` plus that worker's own `cargo clippy`/`cargo check`. All output under
`target/check-time/` in this checkout.

Checkout/branch/process facts at 04:08 (start of this step):

| Where | State |
| --- | --- |
| `pool-6` (mine) | cold: no `target/`, no `node_modules` |
| `pool-1`, `pool-2`, `pool-5` | warm targets, other workers' branches (`734aab0c`, `bd43eb79`, `96d0a7e4` — all behind my base) |
| `pool-3` | actively building a `merge_train` test |
| `pool-4` | running `cargo test --workspace --no-fail-fast` (a full check run) |
| `D:\Mnemo\target` (lead checkout) | warm, idle since 23:43 |

**Quiet-machine protocol** (the brief): immediately before each timed run, take a
process snapshot —

```powershell
Get-CimInstance Win32_Process -Filter "Name='cargo.exe'" | ForEach-Object { $_.CommandLine }
```

— and write it into `target/check-time/load.log` with the run label and timestamp.
If a full `cargo test --workspace` check run was active, the timing is repeated once
the machine is quiet; a run taken under load is kept in the note only if the repeat
never becomes possible, and is labelled as such. `cargo test` timings are
load-sensitive (that is the reason flakes appear under load, see the plan's context).

## What a check run runs today

`.coding/checks.toml` has six commands; after step 10 (`[paths]`) and step 11
(`slow-e2e` split) the ones that still run for a typical Rust change are:

1. `cargo test --workspace --no-fail-fast` — all default-feature test binaries below.
2. `cargo clippy --workspace --all-targets`
3. `npm test --workspace mnemo2`
4. `npm run check --workspace mnemo2`
5. `cargo test -p mnemo2-app --features slow-e2e --test mcp_cli_e2e --test remote_team_e2e --test remote_agent_e2e` (only for changes matching its `[paths]` entry; always for the lead/merge train)
6. `cargo clippy -p mnemo2-app --features slow-e2e --all-targets` (same gating)

### Test binaries in `cargo test --workspace` (static count)

5747 `#[test]`/`#[tokio::test]` functions across 404 Rust files (excluding
`vendor/`, `target/`, `node_modules/`). Mapping of test modules to the binary that
runs them:

| Test binary | Where the tests live | Tests |
| --- | --- | --- |
| `mnemo` lib (unit) | `src/**` (193 files) | 4080 |
| `mnemo` `boundary` | `tests/boundary.rs` | 4 |
| `mnemo` `integration` | `tests/integration/*` (one merged binary, 9 modules) | 102 |
| `mnemo_app` lib (unit, incl. the whole `mnemo2` module tree) | `src-tauri/src/**` (63 files) | 1322 |
| `mnemo_app` `gating` / `webview_udf` / `wry_hard_reload_patch` / `wry_sso_patch` | `src-tauri/tests/*` | 9 |
| `mnemo2-mcp` bin (unit) | `src-tauri/mnemo2-app/src/mnemo2_mcp.rs` + `src/mnemo2_mcp/*` | 193 |
| `mnemo2-node` bin (unit) | `src-tauri/mnemo2-app/src/node/*` | 10 |
| `mnemo-models` bin (unit) | `src-tauri/mnemo2-app/src/mnemo_models.rs` | 4 |
| `mnemo2` bin (unit) | `src-tauri/mnemo2-app/src/main.rs` | 0 |
| `node_e2e` (stays in the normal suite) | `src-tauri/mnemo2-app/tests/node_e2e.rs` | 7 |
| doctests | `cargo test --doc` (separate from nextest) | tbd |

Biggest single test modules: `src-tauri/src/mnemo2/team/tests.rs` (477),
`src/agent/tests.rs` (253), `src/provider/openai/tests.rs` (166),
`src/app/tool/workflow/plan.rs` (137), `src/tool/agent/file_edit.rs` (119),
`src-tauri/src/mnemo2/runtime/tests.rs` (104). The whole `mnemo2` team/runtime/
proof suite runs inside the single `mnemo_app` lib binary.

Already-known process-level numbers (comment in `src-tauri/mnemo2-app/Cargo.toml`,
timed 2026-11-27 quiet + warm): `remote_agent_e2e` 65 s, `remote_team_e2e` 23 s,
`mcp_cli_e2e` 60 s, `node_e2e` 2 s. Those three gated suites alone were ~2.5 min of
every full run before step 11 moved them out.

Precedent worth reusing: `tests/integration/main.rs` documents that merging four
integration targets into one binary cut 1.5–2 min of link time per full run —
per-binary wall time is a real lever, not just test bodies.

## Observed production check-run timings (ledger; no build required)

Mnemo records each check command's own elapsed time in the team ledger
(`.coding/mnemo2/team.json`, `workers[].checks[].detail` = `run by Mnemo: exit 0, <N>s`).
Those are whole-command wall times from real check runs on this machine, so they
include each command's build phase. They need no build to read and they say where
the 20–40 min goes:

| Command | Timed runs | Seconds | Median |
| --- | --- | --- | --- |
| `cargo test --workspace [--no-fail-fast]` | 8 | 936.4, 1141.0, 1145.6, 1200.1, 1213.3, 1256.8, 1296.8, 1338.3 | **1206.7 s (20.1 min)** |
| `cargo test -p mnemo2-app --features slow-e2e --test mcp_cli_e2e --test remote_team_e2e --test remote_agent_e2e` | 7 | 172.9, 177.2, 194.9, 208.4, 224.7, 237.2, 279.7 | 208.4 s (3.5 min) |
| `cargo clippy --workspace --all-targets` | 8 | 1.5, 2.8, 11.2, 30.6, 39.3, 45.8, 52.6, 57.8 | 35.0 s |
| `cargo clippy -p mnemo2-app --features slow-e2e --all-targets` | 7 | 7.6, 14.7, 19.1, 36.7, 45.3, 58.4, 58.5 | 36.7 s |
| `npm test --workspace mnemo2` | 2 | 34.8, 58.6 | 46.7 s |
| `npm run check --workspace mnemo2` | 2 | 9.3, 9.7 | 9.5 s |

Tips behind the rows span `e52c706` … `1bc04d7`; each was one worker's check run in
its own warm pool. Runs whose checks were recorded as worker-observed (no elapsed
detail) are not in the table, so N differs per command.

**Correction (second read, 04:32).** The ledger is live and rolls (18 workers at
04:14, 10 at 04:32): only the two newest `cargo test` rows survived, and **both are
`exit 1` failures**:

- `trainRun01`, 1213.3 s —
  `merge_train::a_conflicting_worker_leaves_the_train_and_runs_alone`
  (`team/tests.rs:18434`) did not observe its four expected notices within its own
  **120 s** wait.
- `steerNotice01`, 1256.8 s —
  `runtime::tests::stale_audit_blocks_high_risk_merge_until_a_fresh_audit`
  (`runtime/tests.rs:2396`) lost a git race: `git commit` → `Unable to create
  …\.git\worktrees\pool-1\index.lock: File exists`.

So the ~20 min figure is solid, and the last two full runs failed on **load**, not
on their branch: the exact defect class this plan targets, and both are fixture
problems — a long fixed wait, and unserialized git in pool provisioning. Every
timed detail visible in the 04:14 snapshot was `exit 0`; these two are not. Other
commands in the current snapshot: `cargo clippy --workspace --all-targets` 11.2 /
30.6 s, slow-e2e suites 194.9 / 237.2 s, slow-e2e clippy 19.1 / 45.3 s; `npm test`
and `npm run check` were recorded **skipped** ("no changed file matches its
paths") — step 10's path rules at work.

**Sum:** 1207 + 208 + 35 + 37 + 47 + 10 ≈ **1544 s (25.7 min)** for a run that
matches the slow-e2e `[paths]` entry (today's worst case), and ≈ **1336 s
(22.3 min)** when the gated suites are skipped. `cargo test --workspace` is **78 %
of the worst case and 90 % of the gated-out case**; every other command together
is under 5.5 min.

Implications for the plan, before any of my own timing:

1. The lever is `cargo test --workspace`. Cutting anything else is noise by
   comparison (step 10's path skips already remove entire commands, which is why
   they pay off most).
2. *Within* `cargo test`, the build+link vs test split is still unknown — that is
   exactly what (a) adds. If build+link dominates, nextest cannot help much (it
   shares cargo's build) and the bigger lever is fewer/lighter test binaries;
   if the test phase dominates, (c)'s nextest comparison is the lever.
3. clippy is cheap when warm (1.5–30 s) and only ~1 min when the branch touched
   the app crates; it is not the bottleneck.
4. The gated slow-e2e suites cost 3.5 min; keeping them out of non-touching
   changes (step 11) is worth more than any single test fix.

Sanity check from transcript fragments (tool output in
`.coding/mnemo2/transcripts/*.json` is truncated, so only fragments survive): the
`mnemo_app` lib binary alone took 35.4–59.9 s (once 131.1 s under load) in six
runs, and `mcp_cli_e2e` 60.05 s — consistent with many minutes spread over ~15
binaries, not with one pathological binary.

## Live observation: one real full check run (04:05:30–04:26:56)

A worker's full `cargo test --workspace --no-fail-fast` ran in `pool-4` while this
step was prepared; I sampled its processes every 10 s (my own build overlapped only
its last 4 min).

- **Total 1406 s (23.4 min)** — under load: a worker's own `cargo clippy` /
  `cargo check` ran beside it.
- **Build+link ≈ 3 s.** The only files relinked at the start were the four bin
  targets at 04:05:33 (`mnemo2.exe`, `mnemo2_mcp.exe`, `mnemo2_node.exe`,
  `mnemo_models.exe`); every test binary was reused from 00:16–00:38.
- **One binary is 81 % of the run.** `mnemo_app-4f05bf720b845169` started 04:07:50
  and was still the only test process at 04:26:24; cargo exited 04:26:56, so it
  took ≈1135 s of the 1406 s. The earlier binaries together took ≈135 s.
- **It is process-latency-bound, not CPU-bound.** 117 s CPU over 1135 s (≈10 % of
  one core), 212 threads, and dozens of concurrent `git.exe` children: `init`,
  `config` ×2, `add`, `commit`, `merge --no-ff`, `worktree add`, `worktree
  remove`, `worktree prune`, `rev-parse`, `merge-base`, `status`, `diff
  --numstat`, `branch -d` — a fresh temp repo/worktree per test.
- `--test-threads` = 32, so 32 tests run at once, each spawning git: the binary
  spends its time waiting on Windows process creation, not on assertions.

Caveat: its exit code is unknown (the ledger row rolled) and the machine was not
quiet. The controlled numbers are in (a).

## (a) Per-binary wall time, build vs test

The ledger totals above bound this measurement: my per-binary test times plus the
measured build must reconcile with a whole-command wall time of ~20 min, and any
large gap is link time or harness overhead.

Method (after the lead's go, on a quiet machine, warm `target/` in this pool —
the cold build is paid once, separately, and reported as such):

```powershell
# build phase, once (cold), then warm no-op
cargo test --workspace --no-run
# test phase: capture the whole log
cargo test --workspace --no-fail-fast
```

Per-binary time = the `test result: … finished in <s>` line that follows each
`Running <binary>` line (and `Doc-tests <crate>` lines); parse with

```
^\s+Running (.+?)(?: \(.*\))?$      -> current binary
^test result: .* finished in ([\d.]+)s -> its wall time
```

Build time = wall time of the `--no-run` build; test time = wall time of the run
minus its (no-op) build. Captured into `target/check-time/a-build.log` and
`target/check-time/a-test.log`.

**Measured** (2026-11-28 04:58:57–05:19:57, tip `bc378728`, `CARGO_INCREMENTAL=0`,
warm `target/`; load: one other worker's heavy command alongside — the build-slot
gate reported 2 in use, CPU 10 % at start):

| Binary | Tests | Wall time | Share |
| --- | --- | --- | --- |
| `mnemo_app` lib (`src-tauri/src/lib.rs`, incl. the whole `mnemo2` tree) | 1320 (2 failed) | **1053.31 s** | **83.5 %** |
| `mnemo` lib (`src/lib.rs`) | 4075 (20 ignored) | 188.06 s | 14.9 % |
| `mnemo2_mcp` bin | 193 | 4.57 s | 0.4 % |
| `mnemo` `integration` | 102 | 3.68 s | 0.3 % |
| `node_e2e` | 7 | 2.21 s | 0.2 % |
| `mnemo` `boundary` | 4 | 0.15 s | — |
| `mnemo2_node` bin | 10 | 0.01 s | — |
| `mnemo_models` bin | 4 | 0.00 s | — |
| `gating` / `webview_udf` / `wry_hard_reload_patch` / `wry_sso_patch` | 1 / 4 / 2 / 2 | 0.00 s each | — |
| `mnemo2` bin | 0 | 0.00 s | — |
| Doc-tests `mnemo` / `mnemo_app` | 2 (ignored) / 0 | 0.00 s | — |
| **Sum of binaries** | 5744 run | **1251.99 s** | — |
| **Whole command** | — | **1260.6 s (21.0 min)** | — |

- Warm build **1.5 s** (nothing to rebuild); cargo overhead between binaries ≈ 7 s.
- Cold build, once, with `CARGO_INCREMENTAL=0`: **249.5 s**.
- For a warm pool and a worker's change, the build is seconds and **the test phase
  is ~99 % of the command's wall time** — and **83.5 % of that is one binary**.
- Exit 101: 2 failures, both `mnemo2::runtime::tests` (see below).
- **215 tests exceeded libtest's ">60 s" notice** in this run: `mnemo2::team::tests`
  134, `mnemo2::runtime::tests` 32, `app::worktrees::tests` 16,
  `mnemo2::team::remote` 9, `remote::repo::tests` 8, `mnemo2::team::check_run` 5,
  `mnemo2::mcp_server::tests` 5, `mnemo2::git_view::tests` 3, and one each
  `memory::health`, `project::git_ops`, `mnemo2::team::merge` (list saved to
  `target/check-time/a-slow60.txt`). Everything else lives in the two big binaries.

**The two failures are load-driven and worth their own backlog item:**

- `mnemo2::runtime::tests::a_lost_follow_up_still_finishes`
  (`runtime/tests.rs:6695`) — `assertion left == right failed: []`: the expected
  notice never arrived.
- `mnemo2::runtime::tests::the_board_notice_reaches_the_actual_lead`
  (`runtime/tests.rs:2396`) — `git ["add", "--", "feature.rs"] failed: fatal:
  Unable to create …\.git\worktrees\pool-1\index.lock: File exists`.

The second is the **same shared git helper that failed `steerNotice01`'s check**
(`stale_audit_blocks_high_risk_merge_until_a_fresh_audit`, also at
`runtime/tests.rs:2396`) in a different checkout: two different runtime tests, two
different runs, one root cause — the runtime fixture's git helper is not
serialized, so concurrent tests inside the one binary collide on `index.lock`.
Step 2's rerun would paper this over as "flaky"; it deserves a fix (a repo per
test, or a lock around the helper).

## (b) The 20 slowest individual tests — nextest + JUnit

Method:

1. `cargo install cargo-nextest --locked`, record `cargo nextest --version`.
2. JUnit report without touching the repo: write
   `target/check-time/nextest.toml` (never committed, under the ignored `target/`):

   ```toml
   [profile.default.junit]
   path = "junit.xml"
   store-success-output = false
   store-failure-output = true
   ```

   and run with `--config-file target/check-time/nextest.toml`.
3. `cargo nextest run --workspace --no-fail-fast --config-file target/check-time/nextest.toml`
   (nextest runs every test by default; it does **not** run doctests).
4. Parse `target/check-time/junit.xml`: each `<testcase name classname time file line>`;
   `time` is the per-test wall time. Sort desc, keep 20. `file`/`line` in the
   report point at the test function; where the attribute is absent, resolve
   `classname` against the module path.
5. For each of the 20: read the test body and classify the cost (see "Static
   slow patterns" for the classes and the sites already known), then write a
   recommendation: **fix** (virtual clock, shorter holds, marker+poll), **move**
   to the slow e2e command, or **keep** (needs the real wait to be meaningful).

### Result: the 20 slowest tests (nextest 0.9.152, installed in 128.7 s)

`cargo install cargo-nextest --locked` → **cargo-nextest 0.9.152 (26ebeda79)**.
JUnit report landed at `target/nextest/default/target/check-time/junit.xml`
(5704 testcases; 5672 PASS lines in `b-nextest.log`).

Caveat: that nextest run was taken under heavy load (4 cargo processes, CPU 19 %
at start, other workers' commands alongside), so **absolute times are inflated**.
Every one of the 20 also appears in cargo test's >60 s list (`over60=Y`), so the
*ranking* is stable even if the seconds are not portable.

| # | Test (`file:line`) | s | Fixture that drives it |
| --- | --- | --- | --- |
| 1 | `mnemo2::team::tests::detached_failed_worker_pools_can_be_deleted_clean_or_dirty_and_reused` (`team/tests.rs:13605`) | **998.7** | `assert_detached_pool_can_be_deleted(false)` **+** `(true)` → the whole pool lifecycle twice |
| 2 | `dispatch_uses_every_ladder_tier_and_refuses_legacy_ids` (`team/tests.rs:10776`) | 575.7 | **5×** `routing_fixture` (a full team + repo + scripted LLM each) |
| 3 | `runtime::tests::stale_audit_blocks_high_risk_merge_until_a_fresh_audit` (`runtime/tests.rs:5028`) | 568.1 | `open_git_team_spawns` + 4 `run_git` + review |
| 4 | `runtime::tests::a_step_with_two_tasks_ticks_only_after_both_close` (`runtime/tests.rs:5940`) | 559.8 | `open_git_team` + 2× `mergeable_worker` |
| 5 | `team::tests::deleting_a_failed_worker_discards_and_frees_its_pool` (`team/tests.rs:13198`) | 501.4 | `init_git` + `open_test_team` + 2× `provision_pool_worker` |
| 6 | `team::tests::agent_retry_after_busy_slots_stays_an_agent` (`team/tests.rs:22638`) | 465.8 | `Rig::start()` + `remote_agent_team` |
| 7 | `team::tests::remote_agent_resume_local_gives_claude_agent_block` (`team/tests.rs:23491`) | 459.5 | `remote_session_rig` + `dispatch_remote_session` |
| 8 | `runtime::tests::high_risk_dispatch_and_review_require_substantive_evidence` (`runtime/tests.rs:4589`) | 455.9 | `open_git_team_spawns` + 2 `run_git` + review |
| 9 | `team::tests::remote_agent_hand_back_checks_node_dirty` (`team/tests.rs:23448`) | 449.7 | `remote_session_rig` + `dispatch_remote_session` |
| 10 | `team::tests::queued_runs_start_in_arrival_order` (`team/tests.rs:18218`) | 449.4 | `check_run_fixture` + `add_checked_worker` |
| 11 | `runtime::tests::merge_requires_tip_checks_and_supports_local_revert` (`runtime/tests.rs:4095`) | 441.1 | `init_git` + 5 `run_git` + review |
| 12 | `team::tests::agent_retry_with_auto_tier_stays_an_agent` (`team/tests.rs:22685`) | 436.0 | `Rig` + `remote_agent_team` |
| 13 | `runtime::tests::review_fix_preserves_scope_evidence_and_requires_delta_review` (`runtime/tests.rs:3189`) | 432.0 | `init_git` + 5 `run_git` + 2 review |
| 14 | `team::tests::finished_audit_releases_its_slot` (`team/tests.rs:5321`) | 426.4 | `nudge_fixture_with` + `provision_agent_worktree` |
| 15 | `team::tests::a_merged_workers_pool_is_reused_by_the_next_dispatch` (`team/tests.rs:12988`) | 424.2 | `init_git` + `make_worker_reviewable` + **2×** `open_test_team` + 2× `provision_pool_worker` |
| 16 | `team::tests::an_audit_ending_with_plain_text_delivers_it_as_its_report` (`team/tests.rs:5400`) | 413.4 | `nudge_fixture_with` + `provision_agent_worktree` |
| 17 | `team::tests::a_clean_review_starts_the_missing_checks` (`team/tests.rs:17719`) | 396.2 | `check_run_fixture` |
| 18 | `team::tests::agent_retry_on_node_respects_the_cap` (`team/tests.rs:22726`) | 395.2 | `Rig` + `remote_agent_team` |
| 19 | `team::tests::pinned_agent_prepare_failure_retry_stays_an_agent` (`team/tests.rs:22971`) | 380.9 | `Rig` + `remote_agent_team` |
| 20 | `team::tests::dispatch_agent_fallback_respects_the_waiting_worker` (`team/tests.rs:22574`) | 379.6 | `Rig` + `remote_agent_team` |

**All 20 are in one binary** (`mnemo_app` lib): 14 in `team/tests.rs`, 6 in
`runtime/tests.rs`. Three of them loop the fixture inside one test (#1 ×2, #2 ×5,
#15 ×2).

**Fixture groups (who drives the spawns):**

- **Team fixture** — `open_test_team` / `open_git_team[_spawns]` / `routing_fixture`
  / `check_run_fixture` / `nudge_fixture_with`: 13 of 20. Each is a fresh temp repo
  (`init_git` = **5 git spawns**: `init -b`, `config` ×2, `add`, `commit`), then
  pool provisioning per worker (`provision_pool_worker` →
  `provision_agent_checkout` in `src/app/worktrees.rs`: `rev-parse --verify`
  (base), `worktree add`, `rev-parse --git-common-dir`, `rev-parse HEAD`,
  `worktree list --porcelain`, ≈ **5–8 spawns per worker**), plus
  `make_worker_reviewable` (3: `add`, `commit`, `rev-parse`) and one `run_git` per
  edit/assertion. A two-worker team test with a few assertions therefore pays
  **≈20–30 git spawns before it asserts anything**, and #1 pays that twice.
- **Remote rig** — `Rig::start()` / `remote_session_rig` / `remote_agent_team`
  (`team/remote_testkit.rs:137`): 7 of 20. It builds an SSH-style rig plus repos
  and is the same 5-spawn `init_repo` chain per repo.
- **Why a 30-spawn test takes 500 s:** the `mnemo_app` binary ran 212 threads and
  dozens of concurrent `git.exe` children at ~10 % of one core (live observation
  above). Windows process creation under 32-way parallelism is the bottleneck, not
  the assertions — so cost scales with the *number of spawns per test*, not with
  the test's own CPU.

**Critical path:** #1 took 998.7 s, and the whole `mnemo_app` binary in the cargo
test run took 1053.31 s — #1 alone is the critical path of the dominant binary in
both frameworks. Splitting/fixing it is worth ~16 min of a 21 min run.

**Recommendations for the follow-up step (fixture reuse first):**

1. **Seed one template repo per test binary** and copy it (plain file copy, 0
   spawns) instead of `init_git` (5) per test; reuse the `.git` dir and reset.
2. **Split #1, #2 and #15** into one test per fixture (they would still be slow,
   but they would run in parallel instead of serially inside one test) — #1 alone
   halves the run.
3. **Serialize or isolate `runtime/tests.rs:2396`** (a repo per test, or a lock
   around the helper): it is the `index.lock` race behind three observed failures
   in two different checkouts.
4. **Do not build a pool with `worktree add` in tests that don't test
   provisioning** — prepare the pool path directly, or share one prepared pool.
5. **Hypothesis to measure next:** the cost is spawn *latency* under parallelism,
   so lowering `--test-threads` (e.g. 8) may be faster than 32 for this binary —
   cheap A/B, and it would also explain why nextest (more concurrency, one process
   per test) came out 2.4× slower in (c).

## (c) nextest vs cargo test (two runs of each, per the lead)

Method: `cargo test --workspace --no-fail-fast` vs `cargo nextest run --workspace
--no-fail-fast` + `cargo test --workspace --doc` (nextest never runs doctests);
two runs each. Load is recorded per run because both are load-sensitive. Both
commands include their own build; nextest's was 0.69 s (`Finished test profile in
0.69s`), cargo's 1.5 s — so the difference below is test execution.

| Run | Window | Load (cargo at start) | Wall |
| --- | --- | --- | --- |
| cargo test #1 | 04:58:57–05:19:57 | 2 (CPU 10 %) | **1260.6 s (21.0 min)** |
| nextest #1 | 05:22:49–06:12:27 | 4 (CPU 19 %) | **2978.4 s (49.6 min)** |
| cargo test #2 | pending | | |
| nextest #2 | pending | | |
| `cargo test --workspace --doc` | pending | | |

**First pair: nextest is 2.36× slower** (2978.4 vs 1260.6 s) on the same suite
(`5704 tests across 13 binaries, 20 skipped`):

| | cargo test | nextest |
| --- | --- | --- |
| Tests run | 5744 | 5704 (+20 skipped) |
| Failed | 2 | **5** |
| Tests over 60 s | 215 | **481** |

Why nextest loses here: it runs **one process per test and all binaries in
parallel**, while this workload is bound by **git process-spawn latency** (the
cargo-test binary sat at ~10 % of one core with 212 threads). More concurrency
means more simultaneous `git.exe` spawns on Windows, so 481 tests became "slow"
instead of 215, and the slowest test went from a >60 s critical path to 998.7 s.

nextest reported **5 failures where cargo test reported 2, with different sets**:
two fast `mnemo` agent tests that pass under cargo test
(`agent::tests::run_turn_records_cancelled_request_stats` 0.57 s,
`agent::tests::run_turn_usage_then_interrupt_records_no_cancelled_row` 0.88 s)
plus three `mnemo-app` team tests (`team::remote::tests::reconcile_releases_only
_unreferenced_checkouts` 319.9 s, `team::tests::a_malformed_paths_table_runs_
everything_and_says_so` 219.1 s, `team::tests::an_unknown_file_runs_every_command`
240.4 s). Process-per-test isolation exposes ordering or shared-state assumptions;
that is a migration cost, not a speed win.

**Verdict so far: do not switch to nextest.** The lever is fewer git spawns per
test and fewer full-fixture builds (see (b)), not a faster runner. Step 12 should
record "measured, not faster" unless the second pair reverses this.

Viability checks already done (no build needed):

- **No suite-wide serialization.** `serial_test` is not a dependency and no
  `#[serial]` attribute exists anywhere in the workspace, so nothing depends on
  libtest's single-process model to keep tests apart.
- **Process-global in-memory caches exist and will go cold per test** under
  nextest: `src/config/mod.rs:545` (`LAST_WRITTEN`), `src/host/models_host.rs:577`
  (`REGISTRY`), `src-tauri/src/mnemo2/team/agent_log.rs:46` and
  `claude_node.rs:293` (path-keyed caches). Per-test they get a fresh process
  (slightly colder, no cross-test lock contention); the JUnit run will show
  whether that moves any test materially.
- **Loopback binds use port 0** at every `TcpListener::bind` site checked (e.g.
  `src/host/laya.rs:1012`, `src/host/models_host.rs:245`, `src/headless/session.rs:1732`),
  so parallel binaries cannot collide on a port. The one fixed host name
  (`MANAGED_HOST`) binds an ephemeral port.
- **Fixed on-disk paths** remain the risk to watch: nextest runs binaries
  concurrently, so any test writing a non-unique path under `target/` could
  collide in a way it cannot today (cargo runs binaries one at a time). Any such
  test shows up as a failure in the nextest run, never as a silent pass.

## (d) Frontend and clippy, warm

After `npm ci --no-audit --no-fund` (root) and `target/mnemo2-dist` exist in this
pool: time each command once warm, three times if each run is under ~2 min:

- `npm test --workspace mnemo2`
- `npm run check --workspace mnemo2`
- `cargo clippy --workspace --all-targets`
- (gated) `cargo clippy -p mnemo2-app --features slow-e2e --all-targets`

**Measured** (2026-11-28, `CARGO_INCREMENTAL=0` for cargo; each command waited
17–41 s for a build slot, and 2–4 cargo processes from other workers ran
alongside — real-world, not quiet-machine):

| Command | Wall time | Note |
| --- | --- | --- |
| `npm ci --no-audit --no-fund` (setup) | 18.1 s | 141 packages |
| `npm test --workspace mnemo2` | **97.8 s** (vitest reports 95.41 s) | 145 files, 1730 tests; **53 % transform, 18 % environment, 17 % import, 6 % test bodies**; vitest itself prints: `isolate: 145 workers spawned · ~2.14 s startup each … at least ~17.23 s faster with isolate: false` |
| `npm run check --workspace mnemo2` | **18.3 s** | svelte-check: 5062 files, 0 errors, 0 warnings |
| `cargo clippy --workspace --all-targets` | **203.6 s** | first clippy run in this pool (checks every dependency, `Finished in 3m23s`); the ledger's *warm* runs are 11.2 / 30.6 s |
| `cargo clippy -p mnemo2-app --features slow-e2e --all-targets` | not run here | gated by `[paths]` (step 11); ledger warm: 19.1 / 45.3 s |

`npm test` is the second-largest single command after `cargo test`, but its own
breakdown says only 6 % is test code: the money is in per-file worker startup and
transform. Two levers for the follow-up: `isolate: false` (vitest's own number:
~17 s) and a transform cache. `npm run check` is cheap.

## (e) The 10 s budget for team and runtime tests (plan f8088ffd step 24)

Goal: no non-`#[ignore]` test in `src-tauri/src/mnemo2/team/**` or
`src-tauri/src/mnemo2/runtime/**` takes over 10 s of real time inside the normal
parallel run `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::`
(32 threads on this machine).

Method: per-test times from the built test binary run directly with cargo's test
environment (`TMP`/`TEMP`/`TMPDIR` = `target`, `GIT_CEILING_DIRECTORIES` = the
checkout, as `.cargo/config.toml` sets them) and
`RUSTC_BOOTSTRAP=1 <binary> mnemo2:: -Z unstable-options --format json --report-time`;
the binary is not rebuilt, only libtest's unstable reporter is unlocked. Other
workers' test runs shared the machine during every measurement.

### Before (branch tip 1727c08c, after the git-seam merge)

- `mnemo2::` filter: **221 s wall** (suite 219.7 s), 1142 passed, 206 ignored.
- **54** team/runtime tests over 10 s. The slowest: the remote-rig check-run tests
  (113–121 s), `a_clean_review_starts_the_missing_checks` (117 s),
  `vendor_default_pricing_prices_configured_models_without_explicit_rows` (112 s,
  three fixtures in one test on real git), `a_test_that_passes_on_rerun_records_a_flake_and_a_backlog_item`
  (109 s), `restart_reconstructs_a_completed_merge_from_git_evidence` (106 s),
  `a_merged_workers_pool_is_reused_by_the_next_dispatch` (105 s),
  `merge_refuses_dirty_remote_worker` (102 s),
  `a_merged_workers_screenshot_still_opens` (95 s), then the check-run family
  (55–85 s), the worker-check fixtures (32–41 s), the path-filter check runs
  (10–20 s) and `a_slow_dirty_read_is_not_paid_twice_before_the_notice` (24.5 s).
- The (b) top 20 had mostly moved already (the git-seam groups C–E put
  `routing_fixture`, `check_run_fixture`, `nudge_fixture_with` and
  `open_git_team` on `TestGit::fake()` by default); what remained was real git in
  test bodies and helpers, real processes, and three real waits.

### After (9f9085bb)

- `cargo test -p mnemo-app --features mnemo2 --lib mnemo2::`: **82 s wall**
  (suite 78.9 s), 1129 passed, 0 failed, 233 ignored, no budget panic.
- Slowest team/runtime test in the timed run: 6.9 s
  (`a_reopened_lead_answers_a_new_prompt`); 6 tests over 5 s, none over 10 s.
- Enforcement: `mnemo2/test_budget.rs` — `TEST_BUDGET` (10 s), `within_budget`
  (boxes the body and races it with `tokio::select!` against a oneshot that a
  `std::thread` fires after `TEST_BUDGET`, so `start_paused` tests are measured in
  real time; a plain `fn` returning a future, because an `async fn` holding the
  large body inline overflowed the debug test-thread stack) and
  `within_budget_sync` (runs the body on its own thread; the caller never waits
  past the budget). All 488 non-ignored tests wrap their body; the policy test
  `every_team_and_runtime_test_runs_within_the_budget` names any that does not and
  allows `// test-budget: exempt <reason>` above the attribute — **0 exemptions**.

### Moved to the fake git

- Pool and agent tests whose only real git was the fixture (10 left the real-git
  tier): `concurrent_dispatches_never_share_a_pool`,
  `two_live_workers_get_different_pool_checkouts`,
  `a_missing_held_pool_still_reserves_its_index`,
  `remote_agent_workers_use_host_slots_not_local`,
  `remote_agent_worker_is_not_the_waiting_local_worker`,
  `a_detached_lead_hands_back_an_unlaunched_agent_worker`,
  `team_status_hides_host_offline_for_finished_workers`,
  `the_trash_sweep_removes_renamed_checkouts`,
  `a_stopped_worker_on_an_open_step_keeps_its_pool`,
  `a_stopped_worker_on_a_done_step_releases_its_pool`,
  `worktree_claim_hands_the_waiting_agent_worker_its_pool`,
  `merge_detaches_the_live_session_before_worktree_cleanup`.
- `a_merged_workers_pool_is_reused_by_the_next_dispatch` (new
  `TestGit::write_exclude` for `info/exclude`), the three vendor-pricing tests.
- `a_merged_workers_screenshot_still_opens`,
  `deleting_a_worker_removes_its_screenshot_archive`: the screenshot clean lists
  tracked screenshots through `Git::run` instead of spawning `git ls-files`
  (`keep_worker_screenshots` takes the team's git).
- The deletion family, unlocked by `FakeGit::run` answering
  `worktree list --porcelain -z` from its registry (covered by
  `contract_worktrees`): `deleting_a_failed_worker_discards_and_frees_its_pool`,
  `leftover_removal_never_leaves_the_worker_folder`,
  `a_deleted_checkout_is_renamed_to_trash_and_deregistered`,
  `deleting_a_target_stops_its_audit`,
  `a_held_checkout_falls_back_to_the_foreground_removal_and_reports_it`,
  `a_pool_held_by_another_record_is_blocked_in_preview_and_deletion`, both
  detached-pool tests, `cleaned_branch_can_be_reviewed_but_not_merged`,
  `deleting_a_worker_stops_it_and_releases_its_record_checkout_and_deletes_its_branch`,
  `deleting_unmerged_worker_work_requires_confirmation`.
- Merge tests that only used `run_git` for setup:
  `merge_closes_a_live_session_before_finishing_its_checkout`,
  `merge_deletes_the_merged_branch_and_keeps_the_work`,
  `a_merge_conflict_halts_with_the_conflicted_files_named`.

### Split (every assertion kept)

- `detached_failed_worker_pools_can_be_deleted_clean_or_dirty_and_reused` →
  `a_detached_failed_worker_pool_can_be_deleted_clean_and_reused` and
  `…_dirty_and_reused` (both on the fake now).
- `dispatch_uses_every_ladder_tier_and_refuses_legacy_ids` →
  `dispatch_uses_the_trivial_ladder_tier`, `…_routine_ladder_tier`,
  `dispatch_folds_the_empty_medium_tier_onto_routine`,
  `dispatch_uses_the_high_ladder_tier`,
  `dispatch_refuses_legacy_tier_ids_and_escalate_as_a_first_pick`.
- `vendor_default_pricing_prices_configured_models_without_explicit_rows` →
  `vendor_default_pricing_prices_a_configured_model_without_explicit_rows`,
  `vendor_default_pricing_resolves_a_tagged_model_after_stripping_the_tag`,
  `a_model_without_any_pricing_is_unpriced_but_keeps_its_tokens`.

### Shortened waits

- `a_slow_dirty_read_is_not_paid_twice_before_the_notice`: a 2 s read in a 3.5 s
  window (was 10 s in 15 s; the same once-fits / twice-does-not ratio).
- `lead_ignores_the_per_state_models_across_a_state_change` (8.4 s → 2.1 s
  isolated): it dropped its own handle on the lead loop before shutdown, which
  had made `Engine::shutdown` wait out its whole loop-release grace.

### Real-git tier (`#[ignore = "real-git tier: …"]`, assertions intact, a
`// Real-git tier: <reason>` line above each)

- Real processes — Mnemo's check run spawns its commands (PowerShell on Windows)
  and hashes trees with `git_ops::content_tree`: `team_run_checks_records_every_command_on_the_tip`,
  `a_clean_review_starts_the_missing_checks`,
  `team_run_checks_without_a_worker_runs_in_the_lead_checkout`,
  `team_run_checks_does_not_count_a_command_that_changes_files`,
  `mnemo_check_run_refuses_a_configured_core_operation`,
  `the_lead_check_run_reports_a_moved_tip`, `two_check_runs_run_one_after_the_other`,
  `a_queued_worker_still_refuses_merge`, `a_panicking_run_frees_the_queue`,
  `a_check_run_leaves_a_heavy_slot_for_workers`; on the fake but still over the
  budget from the command spawns: `team_run_checks_discards_results_when_the_tip_moves`,
  `queued_runs_start_in_arrival_order`, and the path-filter runs
  `a_worker_with_one_code_file_runs_every_check`,
  `a_frontend_only_change_skips_the_cargo_commands`,
  `a_rust_only_change_skips_the_npm_commands`, `an_unknown_file_runs_every_command`,
  `a_command_without_paths_always_runs`, `a_lead_run_ignores_paths`,
  `a_malformed_paths_table_runs_everything_and_says_so`, `an_empty_diff_runs_the_checks`;
  `check_run.rs`' own runs: `a_check_command_that_changes_head_fails_the_run`,
  `a_test_that_passes_on_rerun_records_a_flake_and_a_backlog_item`,
  `a_test_that_fails_again_fails_the_check`, `a_compile_error_is_not_rerun`,
  `a_doctest_plus_unit_failure_is_not_rerun`, `a_command_without_no_fail_fast_is_not_rerun`,
  `a_lead_check_reports_its_snapshot_even_when_the_branch_moves`,
  `a_lead_check_runs_in_the_snapshot_not_the_lead_checkout`,
  `a_lead_check_reports_a_snapshot_it_cannot_prepare`.
- `phase3::content_tree` comparisons (worker-check fixture):
  `a_worker_run_check_on_the_committed_tree_is_recorded`,
  `a_check_run_before_a_later_edit_is_not_recorded`,
  `a_failed_foreign_or_unmeasured_run_is_not_recorded`,
  `a_lead_check_with_the_same_name_still_replaces_it`; the worker's shell /
  run_checks tools: `a_real_shell_check_run_records_a_check_at_turn_end`,
  `a_real_run_checks_run_records_every_passing_check_at_turn_end`.
- Proof runs (a real regression command): `a_proof_run_that_fails_its_check_leaves_the_finding_open`,
  `red_outcome_records_a_passed_check_and_notice`.
- The remote rig (a real hub and node; the node's repository work is real git):
  `remote_check_run_records_at_node_tip`,
  `a_remote_worker_run_does_not_wait_for_the_local_lock`,
  `review_reports_the_dirty_remote_refusal`,
  `remote_check_run_marks_the_host_failed_on_a_missing_command`,
  `watch_over_link_uses_extension`, `merge_refuses_dirty_remote_worker`.
- The worker's git tool runs the git binary:
  `a_dirty_finished_mnemo_worker_is_sent_back_once`,
  `executor_advertises_and_executes_coding_tools`.
- `git mv` renames and `checkout --` in a real status:
  `the_lead_clean_check_ignores_plans_but_the_worker_check_does_not`.
- A stale `.git/MERGE_HEAD` on disk: `restart_reconstructs_a_completed_merge_from_git_evidence`.
- Log and unified diff through the run passthrough:
  `audit_workers_are_read_only_and_unanchored_from_implementer_claims`.

### Found on the way

- A `Parked` event that lands after the lead already reviewed a worker demoted it
  to `NeedsYou` (`team/pump.rs`). On the fake the review races ahead of the park,
  which failed `lead_merges_from_inside_its_own_turn` 1–2 times in 3 runs of
  `mnemo2::runtime::`. The park now leaves InReview, Merging, Conflict and
  Cancelled alone; 3 of 3 runs then passed.

### Open

- The check-run family returns to the fast tier only if Mnemo's check run takes
  its tree probe and HEAD guard through the git seam (`RunChecksTool` →
  `run_all`/`check_tool`, including the `merge_train.rs` call) and the commands
  stop needing a PowerShell process per command — a product change not made here.

## Static slow patterns (candidates until the JUnit ranking lands)

Rough scan of all non-vendor Rust (`#[cfg(test)]` blocks and `tests/` files): 34
real-time sleeps ≥ 0.5 s in test context, 35 `start_paused` tests (virtual clock,
cost ≈ 0), 42 loopback `TcpListener::bind` sites, 56 `Command::new("git")` sites
(many in helpers that build a throwaway repo per test).

### Class A — real waits the test actually pays

Function names and attributes verified in the source; `start_paused` tests are
**not** in this table.

| Site | Test | What it waits for |
| --- | --- | --- |
| `src-tauri/src/mnemo2/team/proof.rs:3391` (5 s) | `timed_out_proof_kills_child_tree` (`#[tokio::test]`) | a timed-out proof's leaked child must not write its marker; the child sleeps 3 s, so the test needs a real ≥3 s window |
| `src-tauri/src/mnemo2/team/proof.rs:3230` (4 s) | `dropped_proof_mid_apply_restores_the_checkout` | seam script sleeps 3 s, then the dropped proof must have restored the checkout |
| `src-tauri/src/mnemo2/team/proof.rs:3325` (4 s) | `dropped_proof_mid_restore_leaves_the_checkout_clean` | same seam, restore side |
| `src-tauri/src/mnemo2/team/proof.rs:3451` (1.5 s) | `a_proof_takes_its_slot_in_the_runtime_config_dir` | a helper thread holds the machine slot so the proof must wait |
| `src/agent/step_verify.rs:466` (4 s) | `timeout_kills_the_child_before_it_can_finish` | the timeout is the subject — keep |
| `src/remote/node.rs:2415` (4 s) | `outage_beyond_budget_fails_turn_boundedly` | the retry budget is the subject — keep or shorten the budget |
| `src/remote/node.rs:2955` (2 s) | `instant_link_death_redials_with_backoff` | backoff timing |
| `src-tauri/src/mnemo2/team/tests.rs:18248` (2.5 s) | `queued_runs_start_in_arrival_order` (`multi_thread`) | the second check run must observe the queue |
| `src/host/models_host.rs:1634` (1.8 s) | `host_stays_up_while_an_instance_holds_a_live_lease` | idle exit versus a live lease |
| `src/host/machine_slots.rs:602` (1.5 s), `:665` (1.2 s) | `slot_crash_child`, `acquire_waits_for_the_held_slot` | slot contention |
| `src/codegraph/mod.rs:3857` (3 s), `:4026` (0.6 s) | `cached_answers_promptly_while_a_build_is_in_progress` … | a fake in-progress build |
| `src/host/memory_watcher.rs:621`, `src/host/config_watcher.rs:315` (0.6 s each) | watcher tests | the debounce is the subject |
| `src/browser/mod.rs:1935` (1 s) | `profile_removal_retries_until_a_lock_is_released` | lock-release retry |
| `src/safety_rules.rs:829` (1.1 s), `src/mcp/mod.rs:896` (1.1 s), `src/remote/link.rs:2491` (1 s) | `reload_picks_up_external_edits`, `idle_timeout_expires_stale_connections_lazily`, `stream_item_gap_fails_stream` | debounce / idle timeout / stream gap |

`src/browser/mod.rs:1864` (`watchdog_probe_does_not_reap_healthy_browser`, 1.5 s)
is `#[ignore]`d (it spawns headless Chromium), so it costs nothing in a normal run.

### Class B — holds and virtual clock (cost ≈ 0; do not "fix")

- `src/provider/openai/tests.rs:5519` (300 s) and `:4370` (30 s) — sleeps inside a
  stub server's `start()`; the comment says "a hold, not an assertion": the
  client's own short timeout ends the test. **Not** a 300 s cost.
- `src/memory/classifier.rs:754` (`start_hanging`, 30 s) — hanging stub; the
  test's own timeout is shorter.
- `src/agent/tests.rs:1108` (`complete`, 11 s) — inside
  `#[tokio::test(start_paused = true)]` → virtual, instant.
- `src-tauri/src/mnemo2/team/tests.rs:9031` (4 s) —
  `explicit_choice_dispatch_never_waits_for_the_classification` is `start_paused`
  → virtual. (An earlier draft listed it as a real wait; it is not.)
- `src-tauri/src/mnemo2/runtime/tests.rs:206` (`complete`, 5 s) — hold inside a
  fake provider; whether any test waits it out is for the JUnit ranking to show.

Caveat: a hold only stays free while the test ends before the hold does; a test
that *asserts* on the timeout pays it in full (see Class A).

### Class C — process spawns and real git (the "rig" cost)

- Real git repos per test: `src-tauri/src/mnemo2/team/remote_testkit.rs:31`,
  `team/tests.rs:1637,1829,16954`, `runtime/tests.rs:2391,2404,3790,3873,7195`,
  `runtime/trace_tests.rs:24`, `team/proof.rs:621,1970`, `team/proving.rs:1743`,
  `tests/integration/headless.rs:581`, `tests/integration/headless_kernel.rs:226`.
  Each is several `git` child processes (init/add/commit/rev-parse ≈ 30–100 ms
  each on Windows).
- **Fixture chains (the ranking input for (b)).** In the dominant binary
  (`team/tests.rs`), `init_git` (`tests.rs:1841`) is **5 git spawns** (`init -b`,
  `config` ×2, `add`, `commit`); every `run_git` edit or assertion is one more;
  `make_worker_reviewable` (`tests.rs:12925`) adds 3 (`add`, `commit`, and
  `rev-parse` through `phase3::tip`); and `provision_worker` (`spawn.rs:257`) runs
  the real pool provisioning, which spawns git per worker (`rev-parse
  --git-common-dir`, `worktree add -b wt/agent-…`, `worktree list`, …). A typical
  team test therefore pays ~10–30 git spawns before its assertions; a
  pool-provisioning test pays the pool chain per worker (2–3 workers = 3× the
  chain). `remote_testkit.rs:45 init_repo` is the same 5-spawn chain for the remote
  tests, copied by `placement.rs:401`, `remote.rs:1702` and `proving.rs:1757`.
- Shell/PowerShell scripts spawned by proof tests (`proof.rs` `run_shell` seams).
- Real Mnemo binaries are spawned only by the e2e tests (`CARGO_BIN_EXE_` at
  `mcp_cli_e2e.rs:190`, `node_e2e.rs:400`, `remote_agent_e2e.rs:251`,
  `remote_team_e2e.rs:388`); of those only `node_e2e` (7 tests, real
  `mnemo2-node` against a loopback hub, 2 s measured) stays in the normal suite.
  Everything else in the normal run talks to in-process stubs or loopback stubs.
- Loopback HTTP stubs (42 binds): each test binds, serves, and waits for the
  client; usually fast, but they are the tests that flake/take longer under load.

### Class D — module-level rigs

- `src-tauri/src/mnemo2/team/tests.rs` — 477 tests, most building a hub + worker
  fixture (git repo, notices, check runs) per test.
- `src/agent/tests.rs` — 253 tests, scripted LLM streams; sleeps are mostly
  virtual or holds.
- `src/provider/openai/tests.rs` — 166 tests, one loopback stub server each.
- `mnemo_app` lib = the entire `mnemo2` tree: whatever the team/runtime suites
  cost lands on one binary.

## Initial recommendations (to be confirmed by the numbers)

1. **Holds are fine; assertions on timeouts are not.** Keep class B; for class A,
   prefer a marker + poll with a short deadline (e.g. the leaked-child test can
   poll for the marker for ~1 s instead of sleeping 5 s, and the seam scripts can
   sleep 300 ms). If a test's whole point is a real timeout, shorten the subject
   (1 s stays 1 s).
2. **Virtual clock where the wait is not the subject** — 35 tests already do it;
   the class-A sites that only need "time passed" should join them.
3. **Move the genuinely long, process-heavy suites** — the three gated e2e suites
   are already out of the worker run (step 11); `node_e2e` stays. Watch `proof.rs`
   shell-seam tests and `models_host`/`embed_download` spawn tests: candidates for
   the slow e2e command if their totals are large.
4. **One binary, many tests** is already used for `tests/integration`; the
   `mnemo_app` lib is the opposite extreme — a single binary whose slowest test
   gates the whole binary's completion.

## Caveats

- nextest is not a drop-in for a `cargo test` gate: no doctests, one process per
  test, different `--test-threads` semantics, `--no-fail-fast` default. (c) must
  compare *totals*, not single binaries.
- Timings under load are not comparable; each measured run is labelled with the
  load snapshot.
- **The machine is never at zero load.** The live Mnemo app runs here
  (`mnemo2.exe --hidden --project D:\Mnemo`, started 18:44 the day before, 2989
  CPU-s; its `mnemo-models.exe` models host 4362 CPU-s; three `mnemo2-mcp`
  servers), i.e. ≈0.2 of a core continuously plus whatever indexing it does.
  "Quiet" in this note means *no other check run and no worker build*, not zero
  CPU — and all production timings above already include that background load.
- Windows process spawn is expensive (git/PowerShell/node), so per-test times on
  this machine are not portable to CI's Linux runners.
- `sccache` wraps `rustc` (`RUSTC_WRAPPER`) for spawned commands; the cold-build
  number therefore already includes cache hits and understates a truly cold build.

## Pending

- (c) second pair on a quieter machine: `cargo test --workspace --no-fail-fast`
  and `cargo nextest run --workspace --no-fail-fast` + `cargo test --workspace
  --doc`, then fill the two "pending" rows and the doctest row.
- Write the follow-up step the lead needs: (b)'s five recommendations, starting
  with splitting/fixing the 998.7 s test (16 min of a 21 min run).
