+++
title = "lint a required-features-gated test target (cargo clippy skips it silently)"
created = "2026-11-27"
evidence = "plan f8088ffd step 11, commit e52c706a: `-p mnemo2-app --all-targets --message-format=json` listed only node_e2e; with `--features slow-e2e` it listed mcp_cli_e2e/node_e2e/remote_agent_e2e/remote_team_e2e and, after touching tests/*.rs, all four re-checked with fresh:false and 0 compiler messages."
+++

Cargo target selection applies `[[test]] required-features`, so a gated test target is INVISIBLE to `cargo clippy --workspace --all-targets` (and to `cargo test --workspace`): the unit's rustc invocation for that target never runs, and no diagnostic mentions the skip. Lint it with a scoped `cargo clippy -p <pkg> --features <feature> --all-targets` command (give it the same `[paths]` entry in `.coding/checks.toml` as the gated suite so ordinary workers still skip it). Evidence it really linted: `--message-format=json` compiler-artifact lines name the target; a fully cached ("fresh":true) run re-emits NO compiler-message lines, so a zero-warning JSON result from a fresh run proves nothing — touch the test sources (mtime only, git-clean) and re-run until the four artifacts report `"fresh":false`.
