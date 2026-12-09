+++
title = "FSEvents announces a change made just before a watch starts — never assume a pre-spawn write is unannounced in a watcher test"
created = "2026-12-08"
evidence = "Fixed in plan d008753f step 2 on wt/agent-ciMwFix2 commit 0a1a7489: the test now drives the private MemoryWatcher::debounce_loop directly with an owned tokio channel and synthetic notify events (both raw and canonicalized path form), plus a plans/p1.md positive control. cargo test -p mnemo --lib host::memory_watcher passes; red check (is_memory_source_path accepting everything) fails at the no-pass assertion."
sources = ["commit:0a1a7489", "test:memory_watcher_ignores_its_own_index_writes", "file:src/host/memory_watcher.rs:580", "plan:d008753f"]
commit = "b7402113d12cd4c2996c8d7dd3106034862a989d"
+++

A test that writes a file BEFORE starting an OS file watcher and relies on "no event announces it" is flaky on macOS: FSEvents can deliver a change made immediately before a stream starts, more often when fseventsd lags under load. It flaked memory_watcher_ignores_its_own_index_writes on the macOS CI leg (build.yml run 48043222611, "it indexed [\"plan:p1\"]") — a test-design defect, not a product bug (a pre-watch event in production costs one harmless reconcile).
