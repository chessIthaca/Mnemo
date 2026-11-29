+++
title = "Mnemo checks stay on cargo test, not nextest; the cost is git spawns per test"
created = "2026-11-28"
evidence = ".coding/openspec/changes/check-time/research.md (2026-11-28 measured runs)"
+++

Measured on Windows (32 cores): cargo test --workspace ~21 min, ~99% test phase (warm build 1.5 s). The mnemo_app lib binary (whole mnemo2 tree) is 83.5% of it, and its slowest test gates the binary. Team/runtime tests are bound by git.exe spawn latency under 32-way parallelism, not by CPU. nextest (one process per test) was 2.36x slower and failed 5 tests where cargo test failed 2, so it is not adopted. Levers: fewer git spawns per test (FakeGit), splitting tests that loop a fixture, re-measuring the top 20. vitest isolate:false saves ~17 s of 98 s.
