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
minus its (no-op) build. Capture into `target/check-time/a-build.log` and
`target/check-time/a-test.log`. **Table to fill:**

| Binary | Wall time | Tests | Note |
| --- | --- | --- | --- |
| (pending) | | | |

Totals to report: cold build wall time, warm build wall time, sum of per-binary
test time, whole-run wall time, and the same numbers for a typical worker run
(run taken while `pool-4`'s full check run was active, if I cannot get a quiet
repeat — labelled).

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

**Table to fill:** rank, test id, file:line, seconds, what makes it slow,
recommendation.

## (c) nextest vs cargo test, medians of three warm runs

Only on a quiet machine (no check run active). Three runs each:

| Run | Command | Wall |
| --- | --- | --- |
| cargo test | `cargo test --workspace --no-fail-fast` | ×3 |
| nextest | `cargo nextest run --workspace --no-fail-fast` | ×3 |
| doctests | `cargo test --workspace --doc` | ×3 |

Comparison: median(cargo test) vs median(nextest) + median(doc). Report all six
numbers, not only the medians, plus the process counts (nextest runs one process
per test, libtest runs N threads in one process) and any test that needs the
libtest-in-process model (`#[should_panic]` is fine; process-global state and
`--test-threads=1`-style tests are the risk). **Table to fill.**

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

**Table to fill.**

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

- Lead's go on disk space → cold build in this checkout (D:), then (a), (b), (d),
  and (c) on a quiet machine.
- Fill every "Table to fill" above, then write the follow-up step the lead needs:
  the slowest tests with a concrete fix / move / keep decision each.
