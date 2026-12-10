# Plan: Check runs heal a broken Rust incremental cache and retry once

## Goal
A cargo check command that fails because Windows left a crate's incremental session unfinalized and its library broken is healed automatically. Mnemo cleans the workspace's own crates in that command's target folder, stops a stuck sccache server through sccache itself, and runs the command once more. The retry's result is the check's result, and the notice and the Checks view say what was healed. The lead no longer cleans up by hand.

## Kind
implementation

## Context
Why: on Windows a cargo build can leave a workspace crate's library inconsistent.
- rustc prints "did not finalize incremental compilation session directory ...-working: Access is denied. (os error 5)" for one or more crates.
- A later link fails with "undefined symbol: anon.<hash>..." or "linking with `rust-lld.exe` failed".
- The broken libraries sit in target/<profile>/deps, so deleting target/<profile>/incremental does not help. `cargo clean -p <each workspace crate>` and a rebuild does.
- A seen cause is a stuck shared sccache server whose rustc children hung for hours while holding handles.
- Today the check fails as if the code were broken, the merge is refused, and the lead cleans up by hand.

Machine facts:
- One sccache server is shared by every project, every worktree and parallel check runs. Mnemo starts it detached (src/host/sccache.rs: start_server, run_probe, the SERVER state, current(), apply_env).
- Stopping a healthy server fails other builds in flight. So only a server with a rustc child older than 30 minutes is stopped, only through `sccache --stop-server`, and a new server is started detached right after. Never kill processes by name.

Where it runs: every Mnemo check run executes commands through RunChecksTool (src/tool/agent/run_checks.rs). That covers:
- worker runs (check_run.rs worker_turn_work);
- the lead check in the .worktrees/check-lead snapshot (run_lead);
- merge-train runs (merge_train.rs);
- a worker session's own run_checks (src/agent/factory.rs).
So the heal lives in the tool's per-command run (run_one), inside the command's lane: same CARGO_TARGET_DIR from lane_env, same slot handling. The caller holds its check-run claim and the machine's check ticket throughout tool.execute, so no other check run builds in that checkout during the clean.
The regression proof (src-tauri/src/mnemo2/team/proof.rs prove_regression) runs its own shell (run_shell), so it gets the heal separately. Remote node runs and cargo-mutants sweeps are out of scope.

Decisions:
- Heal only when the failed command's output has BOTH markers: the incremental-session marker and a link failure. Compile errors, test failures, clippy findings, timeouts (no exit code) and non-cargo commands never heal.
- Retry exactly once; the retry's result is the check's result.
- The note rides in the command's headline: "exit N, Xs; healed a broken incremental cache (cleaned N crates[, restarted sccache]) and retried". The notice, the recorded check detail ("run by Mnemo: <headline>") and the Checks view already show the headline, so no new fields are needed. check_run.rs parse_blocks must keep a headline with inner parentheses whole.
- The setting `[heal] incremental_cache = false` in .coding/checks.toml switches it off. It is read from the checkout the command runs in, so the worker session tool and Mnemo's runs agree without new wiring. Default on; a non-boolean value or an unreadable file means on.
- The crate list always comes from `cargo metadata --no-deps --format-version 1` (packages[].name), never a hard-coded list.

Verification:
- cargo test -p mnemo --lib tool::agent::cache_heal
- cargo test -p mnemo --lib process_tree
- cargo test -p mnemo --lib sccache
- cargo test -p mnemo --lib tool::agent::run_checks
- cargo test -p mnemo-app --features mnemo2 --lib proof
- cargo test -p mnemo-app --features mnemo2 --lib check_run
- cargo test --workspace
- cargo clippy --workspace --all-targets

The crates deny warnings.

## Acceptance scenarios
- A cargo check command whose output has both the 'did not finalize incremental compilation session directory' marker and an 'undefined symbol' link error is cleaned with `cargo clean -p` for every package that `cargo metadata --no-deps` lists, in the same lane target folder, and run once more. The check records the retry's result with 'healed a broken incremental cache (cleaned N crates) and retried' in its headline.
- A failure with only a link error, a compile error, a test failure, a clippy finding or a timeout is reported as before, with no clean and no retry.
- A retry that fails again with both markers is a failure whose headline says the heal did not help, names the cleaned crates and says whether sccache was restarted. There is never a second retry.
- sccache --stop-server runs only when the command's rustc wrapper is sccache and the server has a rustc child older than 30 minutes; a new server is then started detached. A healthy server is never stopped.
- `[heal] incremental_cache = false` in .coding/checks.toml turns the heal off.

## Spec changes

### regression-proof

#### ADDED Requirements

##### Requirement: A broken Rust build cache is healed and the command retried once
When a cargo check command fails and its output shows both that rustc did not finalize an incremental compilation session directory and a link failure (an undefined symbol, or a failed linking step), the system SHALL clean every package of the checkout's own workspace, as listed by cargo metadata, in that command's own target folder, and SHALL run the same command exactly once more; the retry's result SHALL be the check's result and the command's headline SHALL say what was healed. A compile error, a test failure, a lint finding, a timeout or a non-cargo command SHALL never trigger it. A retry that fails the same way SHALL be reported as a failure that names the cleaned crates and whether the build cache server was restarted. It SHALL apply to every check run, to a worker's own run_checks and to the regression proof's runs, and `[heal] incremental_cache = false` in .coding/checks.toml SHALL turn it off.

**Why:** On Windows a build can leave a workspace crate's library inconsistent after rustc fails to finalize its incremental session with Access is denied; the next link fails with an undefined anon symbol. The broken libraries are in target/<profile>/deps, so deleting the incremental folder does not help, while cleaning the workspace's own crates does. The check failed as if the code were broken, the merge was refused, and the lead cleaned up by hand. Both markers are required because a plain link error is a real failure; one retry only, so a real breakage is never hidden behind repeated cleans.

**Decisions:**
- The crate list comes from cargo metadata --no-deps, never a hard-coded list, so any Rust project's checks get the heal.
- The note rides in the command's headline, which the notice, the recorded check detail and the Checks view already show, so no project changes its checks.toml.
- The setting is read from the checkout the command runs in, so a worker session's own run_checks and Mnemo's runs agree without new wiring.

###### Scenario: A broken cache is healed
- **WHEN** a cargo test check fails with the incremental-session marker and an undefined symbol
- **THEN** every workspace package is cleaned in that command's target folder and the command runs once more
- **AND** a passing retry records the check as passed with 'healed a broken incremental cache' in its headline

###### Scenario: A plain failure is not healed
- **WHEN** a check fails with only a link error, a compile error, a test failure or a timeout
- **THEN** nothing is cleaned and the command is not retried

###### Scenario: The heal does not help
- **WHEN** the retry fails again with both markers
- **THEN** the check fails, and its headline says the heal did not help, names the cleaned crates and says whether sccache was restarted

###### Scenario: The heal is switched off
- **WHEN** checks.toml has [heal] incremental_cache = false
- **THEN** a failure with both markers is reported as before

### instance-host

#### ADDED Requirements

##### Requirement: A stuck shared build cache server is restarted only through sccache
The system SHALL stop the shared sccache server only while healing a broken incremental build cache, only when sccache is that command's rustc wrapper and one of the server's rustc children has run for more than 30 minutes, and only through `sccache --stop-server`; it SHALL then start a new server detached from every command tree, and it SHALL never kill a process by name.

**Why:** One sccache server serves every project, worktree and parallel check run on the machine, so stopping a healthy one fails other builds in flight. A server whose rustc children hung for hours holding file handles is what leaves the incremental cache broken, and the clean cannot succeed while it holds the files. Starting the new server detached keeps the rule that the shared cache outlives the command that used it.

**Decisions:**
- The stuck server is stopped before the clean, because it holds the broken files.

###### Scenario: A stuck server is restarted
- **WHEN** a heal runs while the sccache server has had a rustc child for more than 30 minutes
- **THEN** sccache --stop-server runs before the clean and a new detached server is started

###### Scenario: A healthy server is left alone
- **WHEN** a heal runs while the server's rustc children are younger than 30 minutes
- **THEN** the server is not stopped

### regression-proof

#### MODIFIED Requirements

##### Requirement: A broken Rust build cache is healed and the command retried once
When a cargo check command fails and its output shows both that rustc did not finalize an incremental compilation session directory and a link failure (an undefined symbol, or a failed linking step), the system SHALL clean every package of the checkout's own workspace, as listed by cargo metadata, in that command's own target folder, and SHALL run the same command exactly once more; the retry's result SHALL be the check's result and the command's headline SHALL say what was healed. A compile error, a test failure, a lint finding, a timeout or a non-cargo command SHALL never trigger it. A check whose retry fails the same way SHALL be recorded as failed, with a headline that names the cleaned crates and whether the build cache server was restarted. It SHALL apply to every check run and to a worker's own run_checks; a regression proof's run SHALL get the same heal and retry, and the proof SHALL judge the retry's run by its own rules, with the heal named in the outcome's text. `[heal] incremental_cache = false` in .coding/checks.toml SHALL turn it off.

**Why:** On Windows a build can leave a workspace crate's library inconsistent after rustc fails to finalize its incremental session with Access is denied; the next link fails with an undefined anon symbol. The broken libraries are in target/<profile>/deps, so deleting the incremental folder does not help, while cleaning the workspace's own crates does. The check failed as if the code were broken, the merge was refused, and the lead cleaned up by hand. Both markers are required because a plain link error is a real failure; one retry only, so a real breakage is never hidden behind repeated cleans.

**Decisions:**
- The crate list comes from cargo metadata --no-deps, never a hard-coded list, so any Rust project's checks get the heal.
- The note rides in the command's headline, which the notice, the recorded check detail and the Checks view already show, so no project changes its checks.toml.
- The setting is read from the checkout the command runs in, so a worker session's own run_checks and Mnemo's runs agree without new wiring.

###### Scenario: A broken cache is healed
- **WHEN** a cargo test check fails with the incremental-session marker and an undefined symbol
- **THEN** every workspace package is cleaned in that command's target folder and the command runs once more
- **AND** a passing retry records the check as passed with 'healed a broken incremental cache' in its headline

###### Scenario: A plain failure is not healed
- **WHEN** a check fails with only a link error, a compile error, a test failure or a timeout
- **THEN** nothing is cleaned and the command is not retried

###### Scenario: The heal does not help
- **WHEN** a check's retry fails again with both markers
- **THEN** the check is recorded as failed, and its headline says the heal did not help, names the cleaned crates and says whether sccache was restarted

###### Scenario: The heal is switched off
- **WHEN** checks.toml has [heal] incremental_cache = false
- **THEN** a failure with both markers is reported as before

## Steps
- [x] 1. **Heal core: detection, crate list, clean, stuck-sccache restart** Files: src/tool/agent/cache_heal.rs (new), src/tool/agent/mod.rs, src/process_tree.rs, src/host/sccache.rs, Cargo.toml. Intent: a pure, fully testable heal module (fake process runner and clock) that step 2 wires in. src/process_tree.rs: - `pub struct ProcessInfo { pub pid: u32, pub parent_pid: u32, pub name: String, pub started: Option<std::time::SystemTime> }`. - `pub fn list_processes() -> Vec<ProcessInfo>`. On Windows, CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS) with Process32FirstW/NextW. The name is szExeFile. The start time comes from GetProcessTimes: factor a private `creation_filetime(pid) -> Option<u64>` out of process_creation_id, which keeps its output, and convert (ft - 116444736000000000) * 100 ns after UNIX_EPOCH. On Unix, `ps -A -o pid=,ppid=,etime=,comm=` with etime [[dd-]hh:]mm:ss parsed into started = now - etime (macOS has no etimes); name = the file name of comm. - An unreadable process keeps started None and is still listed. Errors give an empty Vec, never a panic. - Add the windows-sys feature "Win32_System_Diagnostics_ToolHelp" to the root Cargo.toml list; no new crate. src/host/sccache.rs: - `pub fn restart_server() -> Result<(), String>`. - binary = current(), else Err("sccache is not on PATH"). - Run `--stop-server` detached through the existing probe path, generalised to `run_probe_within(binary, args, limit)`. New const STOP_TIMEOUT = 30 s, because a wedged stop takes ~15 s. Any exit counts as stopped (no server running exits non-zero). A timeout or spawn failure is Err("sccache --stop-server did not finish within 30 s"). - Then start_server(binary): on success set SERVER = Up{now} and return Ok; on failure set SERVER = Down and return Err naming that RUSTC_WRAPPER stays unset until Settings re-checks. - Never kill a process. src/tool/agent/cache_heal.rs (`pub mod cache_heal;` in mod.rs), exact names: - `pub const INCREMENTAL_MARKER: &str = "did not finalize incremental compilation session directory";` - `pub const STUCK_RUSTC_AGE: Duration` = 30 min. - `pub fn is_cargo_command(command: &str) -> bool`: the first word after leading NAME=value assignments is `cargo`, or a path whose file stem is cargo. - `pub fn broken_incremental_cache(exit_code: Option<i32>, output: &str) -> bool`: exit_code is Some(non-zero); output contains INCREMENTAL_MARKER; and output contains "undefined symbol", or one line contains both "linking with `" and "` failed". None (timeout or not started) is false. - `pub fn workspace_packages(metadata_json: &str) -> Result<Vec<String>, String>`: packages[].name, in order, de-duplicated. Err on bad JSON or no packages. - `pub fn metadata_args(command: &str) -> Vec<String>` and `pub fn clean_args(packages: &[String], command: &str) -> Vec<String>`. metadata = [metadata, --no-deps, --format-version, 1]. clean = [clean, -p, a, -p, b, ...]. Both copy the failed command's `--manifest-path <p>` (or `=p`). clean also copies `--target-dir <d>`, `--release`, and `--profile <p>`. - `pub fn names_sccache(wrapper: &str) -> bool`: the file stem, case-insensitive, is `sccache`. - `pub fn stuck_sccache(processes: &[ProcessInfo], now: SystemTime) -> bool`: some process named rustc / rustc.exe (case-insensitive) has a parent named sccache / sccache.exe and was started more than STUCK_RUSTC_AGE before now. An unknown start time never counts. - `pub struct HelperOutput { pub success: bool, pub stdout: String, pub stderr: String }`. - `#[async_trait] pub trait HealHost: Send + Sync` with: - `async fn run_cargo(&self, args: &[String], cwd: &Path, env: &[(&'static str, PathBuf)]) -> Result<HelperOutput, String>`; - `fn processes(&self) -> Vec<ProcessInfo>`; - `fn now(&self) -> SystemTime`; - `fn rustc_wrapper(&self, cwd: &Path) -> Option<String>`; - `async fn restart_sccache(&self) -> Result<(), String>`. - `pub struct SystemHealHost;` (Default) is the real one: - run_cargo: tokio Command `cargo` in cwd with env, stdin null, bounded by 10 min. - processes: list_processes. - now: SystemTime::now. - rustc_wrapper: in order, a non-blank RUSTC_WRAPPER env var; then crate::sccache::current() as a string (Mnemo hands it out); then build.rustc-wrapper from .cargo/config.toml or .cargo/config in cwd and its ancestors, then $CARGO_HOME (or ~/.cargo)/config.toml. - restart_sccache: spawn_blocking(crate::sccache::restart_server). - `pub struct HealReport { pub cleaned: Vec<String>, pub restarted_sccache: bool, pub restart_error: Option<String> }`. - `pub async fn heal(host: &dyn HealHost, command: &str, cwd: &Path, env: &[(&'static str, PathBuf)]) -> Result<HealReport, String>`, in this order: 1. cargo metadata; parse the packages. A failure or no packages is Err. 2. Only if rustc_wrapper names sccache AND stuck_sccache(processes, now): restart_sccache. Its error goes into restart_error and does not stop the heal. The stop comes BEFORE the clean, because the stuck server holds the files. 3. cargo clean with clean_args. Failure is Err with the stderr tail. - `pub fn heal_note(report: &HealReport, helped: bool) -> String`. "crate" or "crates" follows the count. - helped: `healed a broken incremental cache (cleaned N crates[, restarted sccache]) and retried`. - not helped: `healed a broken incremental cache (cleaned N crates: a, b; restarted sccache|sccache not restarted) and retried, but the heal did not help`. - A restart_error adds `; sccache restart failed: <e>` inside the parentheses. - `pub struct HealedAttempt<T> { pub result: T, pub note: Option<String> }`. - `pub async fn run_with_heal<T, F, Fut>(host: &dyn HealHost, enabled: bool, command: &str, cwd: &Path, env: &[(&'static str, PathBuf)], first: T, view: impl Fn(&T) -> (Option<i32>, String), retry: F) -> HealedAttempt<T>` where F: FnOnce() -> Fut and Fut: Future<Output = T>. - Without enabled, without is_cargo_command, or without broken_incremental_cache(view(&first)): first, note None, no host call. - Heal Err: first, with note `found a broken incremental cache but could not heal it: <e>`, and NO retry. - Otherwise retry exactly once. Its result is returned, with heal_note(report, helped), where helped = the retry is not again broken_incremental_cache. - `pub fn load_heal_setting(checkout: &Path) -> bool`: `[heal] incremental_cache` from checkout/.coding/checks.toml. Default true; only a boolean false turns it off. Tests in cache_heal.rs, exact names, with a FakeHost that records calls in order, a fixed clock and a retry closure counter: - heals_and_retries_once_when_both_markers_are_present - does_not_heal_a_plain_link_error_without_the_incremental_marker - does_not_heal_compile_errors_or_test_failures (also exit None and a non-cargo command) - reports_failure_after_one_unsuccessful_retry (the retry is called once; the note names the crates and "sccache not restarted") - restarts_sccache_only_when_a_child_rustc_is_older_than_the_threshold (31 min restarts, before the clean; 29 min and a non-sccache wrapper do not) - leaves_a_healthy_sccache_server_running - reads_the_crate_list_from_cargo_metadata (a metadata fixture with 3 packages; clean_args carries all three; --manifest-path and --release pass through) - off_switch_in_checks_toml_disables_healing (load_heal_setting false/true/missing; enabled=false makes no host call and no retry) In process_tree.rs: `list_processes_includes_this_process`: its own pid, its parent pid, and started <= now. Done: the verification commands for cache_heal, process_tree and sccache pass; cargo clippy --workspace --all-targets is clean. Don't touch: run_checks.rs, proof.rs, check_run.rs (step 2).
- [x] 2. **Wire the heal into run_checks, the regression proof and the headline parse** Files: src/tool/agent/run_checks.rs, src-tauri/src/mnemo2/team/proof.rs, src-tauri/src/mnemo2/team/check_run.rs. Intent: every cargo command Mnemo runs as a check (worker, lead, merge train, and a worker session's own run_checks) and the regression proof's two runs heal a broken incremental cache once, through step 1's mnemo::tool::agent::cache_heal. The notice, the check detail and the Checks view say so. src/tool/agent/run_checks.rs: - New RunChecksTool fields `heal: Option<bool>` and `heal_host: Arc<dyn HealHost>` (default Arc::new(SystemHealHost)), with builders `with_cache_heal(bool)` and `with_heal_host(Arc<dyn HealHost>)`. - In execute, resolve once: heal.unwrap_or_else(|| load_heal_setting(sandbox root)). Pass it to run_one through a new CommandMode field `heal: bool`, in both the sequential and the lane path. - run_one, after the first run_command_with_env: call run_with_heal(host, mode.heal, command, cwd, mode.env, outcome, view, retry). - view maps RunOutcome::Exited{code, stdout, stderr} to (Some(code), the combined text); every other variant to (None, ""). - retry is the same run_command_with_env call again: same env, same output sink, and slots again only when mode.slotted. - Before the retry, send progress Output for this index: "Mnemo found a broken incremental build cache: cleaning this workspace's crates and running the command once more.\n". - Run the head guard after the first attempt (as now) and again after a retry. - Report CommandFinished once, after the final attempt. - elapsed counts from the first start to the end of the retry; waited is the sum. - CommandRun::Ran gets `heal_note: Option<String>`. command_report appends `; {note}` to the headline, so the block reads `PASS cmd (exit 0, 512.3s; healed a broken incremental cache (cleaned 3 crates) and retried)`, and sets entry["healed"] = note. src-tauri/src/mnemo2/team/check_run.rs: - parse_blocks takes the headline from after ' (' up to the ')' that closes it, counting nested parentheses; unbalanced text runs to the line end. Today it stops at the first ')', which would cut the note. - Nothing else changes: CommandOutcome.detail() and notice_block() already carry the headline. src-tauri/src/mnemo2/team/proof.rs (prove_regression): - Both run_shell calls (at the tip, and without the fix) go through one helper, `run_proof_command(run: &RegressionRun, slots, heal: bool) -> Result<(ShellRun, Option<String>), String>`, using run_with_heal. - view: Finished{success:false, output} is (Some(1), output); Finished{success:true} is (Some(0), output); TimedOut is (None, ""). - env is empty (the main target folder). heal = load_heal_setting(&checkout). - A non-None note becomes the first line of the RedOutcome's output or reason text. - The host comes from a `fn heal_host() -> Arc<dyn HealHost>` that, under cfg(test), takes a thread_local seam like SHELL_SEAM. Traps: - Every new test under src-tauri/src/mnemo2 must start its body with crate::mnemo2::test_budget::within_budget("<name>" (async) or within_budget_sync("<name>" (sync) on the first line. The budget scanner test fails otherwise. - Never hold a slot across the heal's cargo metadata/clean in lane mode: the lane phase already holds one slot for the whole phase. - Change no other behaviour of run_checks: tree probe, changed-files rule, npm install, lanes. Tests: - run_checks.rs `a_broken_incremental_cache_is_healed_and_the_command_retried_once`: a temp cargo crate whose test prints both markers (INCREMENTAL_MARKER and "undefined symbol: anon.1") and panics on its first run only, via a counter file like FLAKY_LIB in check_run.rs. The check command is `cargo test`. A recording fake HealHost answers metadata with one package and clean with success. Expect: PASS; the block holds "; healed a broken incremental cache (cleaned 1 crate) and retried"; entry["healed"] equals the note; the host saw metadata, then clean -p <pkg>. - run_checks.rs `a_switched_off_heal_leaves_the_failure`: the same crate with with_cache_heal(false). Expect FAIL and no host call. - check_run.rs `a_headline_with_inner_parentheses_is_kept_whole`: parse_blocks on a PASS line carrying the note. - proof.rs `a_proof_run_with_a_broken_cache_is_healed_and_retried`, built on the existing SHELL_SEAM proof tests: the tip run fails with both markers once, then passes. Expect one heal, the proof proceeds, and the note is in the outcome text. Done: - cargo test -p mnemo --lib tool::agent::run_checks - cargo test -p mnemo-app --features mnemo2 --lib proof - cargo test -p mnemo-app --features mnemo2 --lib check_run - cargo test --workspace and cargo clippy --workspace --all-targets pass. Don't touch: cache_heal.rs, process_tree.rs, sccache.rs (step 1); fix step 1 code only through a review finding.
- [x] 3. **Integration check, Mnemo rebuild and live check** (no-code research marker: lead-only verification) Files: none changed. After both steps merge, the lead runs the lead check, rebuilds Mnemo with `npm run rebuild:mnemo2`, and checks that a check run still records its headline.

## Decisions
- 2026-12-10: no spec impact: check-runs: how a run is queued, scoped and reported does not change. The retry happens inside a command's execution and is specified with the flake rerun in regression-proof. parse_blocks only stops truncating a headline that contains parentheses.
- 2026-12-10: run_with_heal takes a HealTarget struct instead of eight arguments: the crate denies clippy::too_many_arguments, and the regression-proof spec forbids growing #[allow].
- 2026-12-10: spec impact none confirmed for healCore01: The new public types (HealTarget, HealHost, HealReport, HelperOutput, ProcessInfo) are internal plumbing. The behaviour they serve is specified by this plan's regression-proof and instance-host deltas. (signals: 24: public type: src/process_tree.rs: pub struct ProcessInfo {; public field: src/process_tree.rs: pub pid: u32,; public field: src/process_tree.rs: pub parent_pid: u32,)
- 2026-12-10: spec drift d1 waived: It is still true that Mnemo keeps no watchdog. Nothing monitors the server or ends it on a timer, and sccache's idle timeout still ends a healthy one. The new requirement only stops a server that is already stuck, and only at the moment a broken-cache heal runs; the heal watches nothing between check runs.

## Interfaces
- 2026-12-10: Step 1 owns src/tool/agent/cache_heal.rs, src/process_tree.rs, src/host/sccache.rs, src/tool/agent/mod.rs and Cargo.toml. Step 2 owns src/tool/agent/run_checks.rs, src-tauri/src/mnemo2/team/proof.rs and check_run.rs. Step 2 is dispatched after step 1 merges and only calls step 1's public API.
- 2026-12-10: mnemo::tool::agent::cache_heal exports: - HealHost (async run_cargo(args, cwd, env: &[(&'static str, PathBuf)]) -> Result<HelperOutput, String>; processes(); now(); rustc_wrapper(cwd); async restart_sccache()) - SystemHealHost - run_with_heal(host, enabled, command, cwd, env, first, view: Fn(&T) -> (Option<i32>, String), retry: FnOnce() -> Future<Output = T>) -> HealedAttempt<T>{result, note} - load_heal_setting(checkout) -> bool - is_cargo_command, broken_incremental_cache, heal, heal_note, INCREMENTAL_MARKER, STUCK_RUSTC_AGE mnemo::process_tree exports ProcessInfo{pid, parent_pid, name, started: Option<SystemTime>} and list_processes(). mnemo::sccache exports restart_server() -> Result<(), String>.
- 2026-12-10: run_with_heal takes its target as one struct, because clippy::too_many_arguments is denied and #[allow] must not grow: `pub struct HealTarget<'a> { pub host: &'a dyn HealHost, pub enabled: bool, pub command: &'a str, pub cwd: &'a Path, pub env: &'a [(&'static str, PathBuf)] }` `pub async fn run_with_heal<T, F, Fut>(target: HealTarget<'_>, first: T, view: impl Fn(&T) -> (Option<i32>, String), retry: F) -> HealedAttempt<T> where F: FnOnce() -> Fut, Fut: Future<Output = T>` Its behaviour is unchanged from step 1's text. heal() keeps (host, command, cwd, env). Step 2 builds a HealTarget at each call site.

## Progress
- 2026-12-10: Step 1 dispatched to healCore01 (routine). Step 2 waits for step 1's merge. Drift preview at create: the regression-proof conflict is fixed by revising the added requirement (a proof judges its retry by its own rules). The instance-host "keeps no watchdog" statement stays true (the heal monitors nothing; it only stops an already-stuck server while healing): waive at close.
- 2026-12-10: Agreed with the user (2026-12-10): once this plan lands, plan a follow-up on the plan tools with two parts. (1) spec_deltas: `added` plus `revised_because` for a requirement the same plan already added is refused with "already exists". Either accept it as a revision, or make the tool descriptions say "use modified". (2) plan_create/plan_update read the prose fields (goal, context, steps, interfaces, acceptance) from a Markdown file under .coding/tmp/plan-drafts/ with fixed sections. The structured spec_deltas stay in JSON. The board parses the file into the same fields and runs every gate. Why: a large step spec escaped inside a JSON tool call broke twice while this plan was being created.
- 2026-12-10 step 1 done: step 1 merged: healCore01 (healCore01) on deepseek-flash, merge commit 7c884d04; review: Re-review after the review_fix: the only change is .kill_on_drop(true) on the cargo helper builder, so a timed-out metadata or clean is killed. Everything else is as reviewed at f0057f4f. No findings open.
- 2026-12-10: Follow-up plan, part (3), agreed with the user on 2026-12-10. The dispatch of healWire01 was launched without `isolation: "worktree"` from its claude_agent block and stayed at agent_phase awaiting_launch, invisible in Mnemo, until a manual team_agent_started. Fix, in order: (a) find out why registration depended on isolation; then have gate-agent register any launch that carries a valid launch token, whatever its isolation field; (b) if isolation really matters, gate-agent denies the launch with a hint naming the missing field; (c) a lead notice for a worker still awaiting launch a few minutes after dispatch, naming team_agent_started. Afterwards delete the lead's memory note mnemo-agent-launch-block.
- 2026-12-10 step 2 done: step 2 merged: healWire01 (healWire01) on claude-code/sonnet, merge commit d38c2a16; review: Step 2 matches the plan. The heal is wired into RunChecksTool::run_one, which covers every check run and workers' own run_checks, in both the sequential and the lane path. It is also wired into both prove_regression runs, and parse_blocks keeps a nested-paren headline whole. The worker added one_line folding for multi-line heal-failure notes, which a headline needs. No findings.
- 2026-12-10 step 3 done: The lead check before the rebuild passed 7/7 at d38c2a16. Rebuilt with npm run rebuild:mnemo2, which waited for the FactoryGame worker instead of forcing. The lead check on the rebuilt build passed 7/7, and the new runner records headlines normally ("run by Mnemo: exit 0, 60.3s"). A real broken incremental cache cannot be produced on demand, so the heal itself is proven by the real-crate run_checks tests.
