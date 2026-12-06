+++
title = "inherited __COMPAT_LAYER makes Edge exit 0 before printing its DevTools URL"
created = "2026-12-06"
evidence = "Reproduced on the user's Windows machine 2026-12-05 by bisecting the 103 inherited environment variables; guarded by src/browser/mod.rs test browser_config_clears_the_compat_layer (red before the env line, green after)."
+++

Root cause: a Mnemo spawned from Claude Code's MCP server inherits the Claude app's `__COMPAT_LAYER=DetectorsAppHealth`. chromiumoxide passes the parent environment to the browser it spawns; Edge then exits 0 immediately after creating its profile without ever printing "DevTools listening on ws://...", so the launch fails with "Browser process exited with status ExitStatus(0) before websocket URL could be resolved, stderr: BrowserStderr(\"\")". Bisecting every inherited variable showed __COMPAT_LAYER alone reproduces it; setting it empty or removing it makes Edge start. Fix pattern: set `.env("__COMPAT_LAYER", "")` on chromiumoxide's `BrowserConfig` builder (process_envs is applied via `Command::envs` on top of the inherited environment, so an empty value overrides it); harmless on macOS/Linux, so it is set unconditionally in `browser_config()` (src/browser/mod.rs). When diagnosing any "process exited 0 with empty stderr" launch failure, check the inherited Windows app-compat variables first.
