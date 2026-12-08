Endpoint API keys can optionally live in the OS keychain (Windows Credential Manager, macOS Keychain) instead of plain text in ~/.mnemo/keys.toml. The user switches it in Settings > Safety, both ways, without losing a key. It is off by default, and existing setups behave exactly as today.

WHY. The 2026-09 security review (LOW-3) found endpoint API keys stored as plain text at rest in ~/.mnemo/keys.toml (user-only DACL on Windows, 0600 on Unix). An OS keychain tightens that. Backlog d88c5e6d.

USER DECISIONS (2026-12-08):
- Optional and off by default. The user turns it on as an option in the Settings dialog: a section on the Settings > Safety page. Nothing is migrated without the user's action.
- It must work on both Windows (Credential Manager) and macOS (Keychain). Other platforms build unchanged and report the option as unavailable.
- Switching moves every existing endpoint key to the new place, and back again when switched off. A key is never lost: the new place is written before the old one is cleared.

LEAD DECISIONS:
- Scope is endpoint API keys only. MCP OAuth tokens (`mcp-*` entries in keys.toml, written by src/mcp/oauth.rs on every refresh) stay in the file.
- keys.toml keeps one table per endpoint. A keychain-held key is the reference `api_key = "keychain:<endpoint>"`, so the file still lists which endpoints have a key and a hand edit can see it. The OS item is service "mnemo", account = the endpoint name.
- A reference the keychain cannot answer (item deleted outside Mnemo, access denied, another OS) is never dropped and never replaced. Mnemo treats that endpoint as having no key and reports the names, so the user can re-enter them.

PAIRED RUN. Steps 1 and 2 are one change written twice for the spec experiment in plan 79652711 (lean vs full step specs for Opus workers): step 1 is the full spec (arm A), step 2 the lean spec (arm B). Each worker implements only its own step. Only one of the two merges; step 3 builds on whichever does.

CODE ANCHORS. src/config/keys.rs (KeyStore, KeySource, restrict_permissions); src/config/mod.rs (Config::load ~244, save_all ~345 / save_all_inner); src/config/general.rs (GeneralSection); src/config/patch.rs (apply_endpoints ~270); src/headless/setup.rs (set_api_key ~1592, has_api_key, load_config ~1421, the apply_endpoints callers ~1495/~1540); src/headless/setup/endpoint_detail.rs (upsert_endpoint_detail ~322, key carry ~452, apply_endpoints ~570); src/mcp/oauth.rs (McpTokenStore, which loads and saves keys.toml through KeyStore). The Safety page: src-tauri/src/mnemo2/safety_settings.rs, mnemo2/src/lib/safetySettings.ts, mnemo2/src/components/SafetyPage.svelte. macOS is proven only by CI (.github/workflows/build.yml has windows-latest and macos-latest jobs running cargo test --workspace).

VERIFY. cargo test -p mnemo --lib config:: ; cargo test -p mnemo --lib headless::setup ; cargo test -p mnemo --test boundary ; cargo clippy --workspace --all-targets ; the real-keychain test on this Windows machine: cargo test -p mnemo --lib os_keychain_round_trip -- --ignored. Step 3: cargo test -p mnemo-app --features mnemo2 --lib -- mnemo2::safety_settings ; from mnemo2/: npx vitest run src/components/SafetyPage ; npx svelte-check. Mnemo runs .coding/checks.toml on each final commit.
