+++
title = "Mnemo check-run cost after scopes and lanes (measured 2026-11-29)"
created = "2026-11-29"
evidence = "Lead check notice at 894ccd57 (6 passed, real-git 'Not run (on request only)'); team_status check_activity durations; du of .worktrees/*/target/lane-clippy."
+++

Checks.toml now has [scope] and [lanes] tables.
- Worker runs and merge trains run 4 worker-scope commands: cargo test, cargo clippy, npm test, npm check. They took 4-8 min on a loaded machine; path filters skip npm for Rust-only changes and Rust for frontend-only changes.
- The lead check adds the two slow-e2e commands. At 894ccd57 it took 17.9 min wall against 27.9 min summed command time: the main lane (cargo test + e2e test) sets the total, and the clippy and node lanes overlap it.
- The real-git tier runs only with team_run_checks {on_request: true}, which the human must ask for.
- Each checkout's clippy lane builds in target/lane-clippy, 2.6-3.8 GB per checkout.
- Under load, 10 s budget overruns now get one flake rerun, grouped into one backlog item.
