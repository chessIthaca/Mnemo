+++
title = "a new public Rust function here cannot take more than 7 arguments"
created = "2026-12-10"
evidence = "cargo clippy -p mnemo --lib --tests failed with \"this function has too many arguments (8/7)\" on src/tool/agent/cache_heal.rs:423; tests/integration/policy.rs lines 384-401 fail when a file's #[allow(...)] count grows; the struct version passes clippy --workspace --all-targets (exit 0)."
sources = ["commit:f0057f4f", "file:src/tool/agent/cache_heal.rs", "file:tests/integration/policy.rs:384", "plan:ebcbdbef"]
commit = "e1cd79c0cbb70f966ada5c93183c63dd4cd926a7"
+++

`#![deny(warnings)]` at src/lib.rs turns clippy's default `too_many_arguments` (threshold 7) into a hard build error, and `#[allow(clippy::too_many_arguments)]` is not an escape: tests/integration/policy.rs freezes the per-file `#[allow(...)]` counts (ALLOW_COUNTS), so any file that gains one fails the policy test. Rule: when a designed signature needs 8+ parameters, bundle fields into a small public struct instead. Precedent: plan ebcbdbef step 1 — `run_with_heal(host, enabled, command, cwd, env, first, view, retry)` (8 params) became `run_with_heal(HealTarget{host, enabled, command, cwd, env}, first, view, retry)` (4 params) after `cargo clippy -p mnemo --lib --tests` failed at src/tool/agent/cache_heal.rs. A root clippy.toml threshold bump would weaken the lint for every crate; the lead rejected that option.
