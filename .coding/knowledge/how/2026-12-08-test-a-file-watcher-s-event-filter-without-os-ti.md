+++
title = "test a file-watcher's event filter without OS timing — FSEvents reports changes made just before a watch starts"
created = "2026-12-08"
evidence = "The build.yml macOS job failed in run 48043222611 and passed in v2.12.0 run 47665775108, on the same image macos-26-arm64 20261130.0538.1. The examples job in 48043222611 failed with 7 dead_code errors in src/tool/steering.rs. Both are fixed by the rewritten test and the cfg_attr gating."
sources = ["file:src/host/memory_watcher.rs", "file:src/tool/steering.rs", "file:.coding/checks.toml", "test:memory_watcher_ignores_its_own_index_writes"]
commit = "6ed016071b0a495ca6bc0e87a882bb6fc476b388"
+++

On macOS, FSEvents (notify's RecommendedWatcher) can deliver an event for a file written shortly BEFORE the stream was created. It does this more often when fseventsd lags under a loaded test run. So a test must never assume that a file written before MemoryWatcher::spawn (or the codegraph watcher) stays unannounced. memory_watcher_ignores_its_own_index_writes relied on that. It passed on macOS at v2.12.0, then failed deterministically on the same runner image two days later, with "1 indexed ... plan:p1".

Pattern for a "must NOT trigger" assertion: skip the OS watcher. Drive the private debounce loop (MemoryWatcher::debounce_loop) through a tokio channel the test owns:
- Inject `notify::Event`s in both raw and canonicalized path form (/var -> /private/var on macOS, \\?\ on Windows).
- Assert no pass ran after several debounce intervals.
- Add a positive control: inject one real source event and require that it IS indexed, so the negative assertion can't pass vacuously.
- Drop the sender and require the loop to exit.

Keep exactly one OS-level test (memory_watcher_indexes_a_new_spec_live) for real delivery, with generous polling.

Related build guard: `.coding/checks.toml` has a lead-scope `cargo check -p mnemo --no-default-features --features kernel,headless --example second_consumer`. Without it, a kernel helper whose only caller is the `app` slice compiles under the default features but breaks build.yml's examples job (#![deny(warnings)] turns dead_code into errors). The fix for such a helper is `#[cfg_attr(not(feature = "app"), allow(dead_code))]`, not `#[cfg(feature = "app")]`, so its unit tests compile in every feature set.
