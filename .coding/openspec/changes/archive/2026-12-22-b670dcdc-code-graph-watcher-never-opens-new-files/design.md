## Decisions

- 2026-12-22: no spec impact: src/host/config_watcher.rs and src/host/memory_watcher.rs are only named under Don't touch; the config-files and memory-search behaviour does not change.
- 2026-12-22: src/codegraph/watcher.rs joins WINDOWS_CFG_FILES in tests/integration/policy.rs (kept sorted by path) with the reason "notify's default Windows watcher opens each created file to classify it; the code-graph watch asks for extended notifications or drops create notifications instead". The step may touch tests/integration/policy.rs for that one entry only. The code really differs by platform: the non-Windows branch keeps Config::default(), and the Windows tests cannot run elsewhere.
