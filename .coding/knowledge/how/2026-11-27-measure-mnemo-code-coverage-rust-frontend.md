+++
title = "measure Mnemo code coverage (Rust + frontend)"
created = "2026-11-27"
evidence = "coverage.md in .coding/openspec/changes/test-quality, measured at 0bb3eaaa"
+++

Rust: from the repo root `cargo llvm-cov --workspace --ignore-run-fail --json --summary-only --output-path target/cov/rust.json` (cargo-llvm-cov 0.9.2). Use --ignore-run-fail, not --no-fail-fast: llvm-cov writes no report when any test fails, and the two flags are mutually exclusive. Frontend: mnemo2 has @vitest/coverage-v8 pinned to the vitest version; from mnemo2/ `npx vitest run --coverage --coverage.provider=v8 --coverage.reporter=json-summary --coverage.reportsDirectory=../target/cov/ts`. Baseline 2026-11-26: Rust 90.5% lines, frontend 88.0%. Per-file tables in .coding/openspec/changes/test-quality/. Known flake: mnemo2-app testutil::closed_port drops its listener, so the port can be reused before the refused-connection test connects.
