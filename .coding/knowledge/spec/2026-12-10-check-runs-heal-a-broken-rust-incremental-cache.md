+++
title = "check runs heal a broken Rust incremental cache once (both markers; clean workspace crates; stuck-sccache stop)"
created = "2026-12-10"
evidence = "tests heals_and_retries_once_when_both_markers_are_present, a_broken_incremental_cache_is_healed_and_the_command_retried_once, a_headline_with_inner_parentheses_is_kept_whole, a_proof_run_with_a_broken_cache_is_healed_and_retried"
sources = ["file:src/tool/agent/cache_heal.rs", "file:src/tool/agent/run_checks.rs", "file:src-tauri/src/mnemo2/team/proof.rs", "file:src/host/sccache.rs"]
commit = "d38c2a1672615ba8c8a65f1ffc10b78d3bacaf45"
+++

How the heal works: every cargo command Mnemo runs as a check (worker, lead snapshot, merge train, a worker session's own run_checks) and both regression-proof runs go through mnemo::tool::agent::cache_heal::run_with_heal.

When it heals:
- Only after a real non-zero exit, and only when the output has BOTH "did not finalize incremental compilation session directory" AND either "undefined symbol" or a "linking with `...` failed" line.
- Compile errors, test failures, lint findings, timeouts and non-cargo commands never heal.

What a heal does:
1. Lists the crates with `cargo metadata --no-deps` (an empty list is an error, so there is never a bare `cargo clean`).
2. If the rustc wrapper is sccache and an sccache-parented rustc is older than 30 minutes, runs `sccache --stop-server` and starts a new detached server (sccache::restart_server). This happens BEFORE the clean, because the stuck server holds the files.
3. Runs `cargo clean -p <each>` in the command's own target folder: the lane's CARGO_TARGET_DIR, plus --target-dir, --manifest-path, --release and --profile copied from the failed command.
4. Retries exactly once.

A failed heal (metadata or clean) gives no retry, and the note says "could not heal it".

What gets reported:
- The note rides in the command's headline: "exit N, Xs; healed a broken incremental cache (cleaned N crates[, restarted sccache]) and retried[, but the heal did not help]". That shows in the notice, the check detail and the Checks view, and the entry also gets `healed`.
- check_run::parse_blocks matches nested parentheses so the note survives.
- Notes are folded to one line.

Off switch: `[heal] incremental_cache = false` in the checkout's own .coding/checks.toml; only a boolean false turns it off.

Tests: the fake HealHost and fixed clock are in cache_heal.rs. A real tiny crate that prints both markers on its first run is in run_checks.rs.
