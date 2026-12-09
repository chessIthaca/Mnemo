+++
title = "check where Mnemo keeps endpoint API keys (keys.toml vs OS keychain) without printing a key"
created = "2026-12-08"
evidence = "Manual Windows check on 2026-12-08: the switch to the keychain, then trivial DeepSeek and Ollama workers ran after a restart, then the switch back; cmdkey listed Deepseek.mnemo, Gemini.mnemo and Ollama.mnemo."
sources = ["file:src/config/keychain.rs", "file:mnemo2/src/components/SafetyPage.svelte", "file:.github/workflows/build.yml"]
commit = "b85970190e95a0e5519d7255c0628084a002524c"
+++

Settings > Safety > "API keys" switches storage; config.toml gets `[general] key_storage = "keychain"` (omitted in file mode). In keychain mode keys.toml keeps one table per endpoint with `api_key = "keychain:<endpoint>"`; MCP `mcp-*` token tables stay plain.

On Windows the items are generic credentials named `<endpoint>.mnemo` (cmdkey shows `Target: LegacyGeneric:target=<endpoint>.mnemo`, `User: <endpoint>`). List them from PowerShell: `cmdkey /list | Select-String 'Target:' | ? { $_.Line -match 'mnemo' }`. From Git Bash, cmdkey's output is unreadable to grep, which falsely shows no items.

To inspect keys.toml safely, parse it with tomllib and print each table's name with "keychain-ref", "plain (len N)" or "none", never the value. A round trip file → keychain → file leaves identical key lengths and removes the `.mnemo` items. A running app needs a restart (`npm run rebuild:mnemo2`) to prove it reads keys from the keychain alone, because it loaded the plain-text keys at start.

Real-store unit test on this machine: `cargo test -p mnemo --lib os_keychain_round_trip -- --ignored`. macOS is covered only by build.yml's macos job, which runs on workflow_dispatch or a v* tag.
