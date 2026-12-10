A cargo check command that fails because Windows left a crate's incremental session unfinalized and its library broken is healed automatically. Mnemo cleans the workspace's own crates in that command's target folder, stops a stuck sccache server through sccache itself, and runs the command once more. The retry's result is the check's result, and the notice and the Checks view say what was healed. The lead no longer cleans up by hand.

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
