# Plan: Release v2.11.0: fold the remaining open PRs (notify 9, async-tungstenite 0.35, CodeQL pins, agent image test)

## Goal
Release PR 2.11.0 also includes every other open PR on GitHub, so the release is one big merge: the notify 9 and async-tungstenite 0.35 major bumps, the two CodeQL action pin bumps, and the agent-image test from the unmerged branch.

## Kind
implementation

## Context
The user wants one big merge: every open PR on chessIthaca/Mnemo folded into the release branch.
- Already folded: #170 (cookie), #164 (cargo minor group), #163 (npm minor group).
- Left: Dependabot #165 (notify 8.2.2 to 9.0.0), #166 (async-tungstenite 0.32.1 to 0.35.0), #161 and #162 (github/codeql-action init and analyze, 4.39.4 to 4.39.5), plus the branch origin/wt/agent-coverage-agent-images. That branch has no PR. Its one commit, 1767529b, adds the test agent_image_reads_a_registered_agent_workers_transcript_image to src-tauri/src/mnemo2/team/tests.rs, which conflicts only because that file has since been split into topic files under src-tauri/src/mnemo2/team/tests/.

Where the crates are used:
- notify (root Cargo.toml line ~83, `notify = "8"`): src/codegraph/watcher.rs, src/host/config_watcher.rs, src/host/memory_watcher.rs. They use RecommendedWatcher, RecursiveMode, Watcher, EventKind, and event::{AccessKind, AccessMode, CreateKind, ModifyKind, DataChange}.
- async-tungstenite (root Cargo.toml line ~133, optional, behind feature `remote`): src/remote/link.rs and src/remote/pairing.rs. They use tokio::client_async_with_config / accept_async_with_config, WebSocketStream, TokioAdapter, tungstenite::{Message, Bytes, Error, protocol::WebSocketConfig}.

CodeQL pins in .github/workflows/codeql.yml: replace `github/codeql-action/init@1bd86f2fdb4b86187fa4059f16f31a3202acc9ea # v4` and `github/codeql-action/analyze@1bd86f2fdb4b86187fa4059f16f31a3202acc9ea # v4` with `@915412ff23e8b7659517e607487dbeae018f2934 # v4`. These are the exact SHAs from Dependabot PRs #161 and #162.

Verify:
- `cargo build --workspace --all-features`
- `cargo test -p mnemo --features remote --lib remote`
- `cargo test -p mnemo --lib watcher`
- `cargo test --test integration cargo_lock_keeps`
- `cargo test -p mnemo-app --features mnemo2 --lib agent_image`
- run_checks

## Acceptance scenarios
- Cargo.lock has notify 9.0.0 and async-tungstenite 0.35.0, and cargo build --workspace --all-features succeeds
- The remote and watcher tests pass with the remote feature on
- agent_image_reads_a_registered_agent_workers_transcript_image passes in agent_watch_tests.rs
- codeql.yml pins 915412ff23e8b7659517e607487dbeae018f2934 for both init and analyze

## Steps
- [x] 1. **Fold notify 9, async-tungstenite 0.35, the CodeQL pins and the agent-image test** — Files: Cargo.toml (root), Cargo.lock, src/codegraph/watcher.rs, src/host/config_watcher.rs, src/host/memory_watcher.rs, src/remote/link.rs, src/remote/pairing.rs, .github/workflows/codeql.yml, src-tauri/src/mnemo2/team/tests/agent_watch_tests.rs (and src-tauri/src/mnemo2/team/tests.rs only if a helper the test uses must be made visible to the topic file). 1. Root Cargo.toml: `notify = "9"`, and async-tungstenite version "0.35" with the same features (handshake, futures-03-sink, tokio-runtime) and default-features = false. Then `cargo update -p notify -p async-tungstenite`. Cargo.lock must keep no [[patch.unused]]. If a renamed feature is refused, find its 0.35 name in the crate's Cargo.toml under ~/.cargo/registry and use that. 2. Fix every compile error from the API changes in the files listed, keeping behaviour identical: the same watched paths and recursion, the same event filtering (the event_is_indexable logic and the ModifyKind/CreateKind matching), the same WebSocket config, handshake and message handling. Don't add features or refactor beyond what the new APIs need. If notify 9 renames or drops an event variant the filters match, map it to the equivalent and say so in the commit message. 3. .github/workflows/codeql.yml: replace the two pins exactly as the context gives. 4. Port the test `agent_image_reads_a_registered_agent_workers_transcript_image` from commit 1767529b (`git show 1767529b`) into src-tauri/src/mnemo2/team/tests/agent_watch_tests.rs, next to the other agent-watch tests, using the same helpers (agent_watch_fixture, write_agent_transcript, start_agent) as the other tests in that file reach them. Keep the within_budget call with the test name on one line (the test_budget lint). The test name stays exactly as written. 5. Run every verify command in the plan context, then run_checks. Traps: the `remote` feature is off by default, so build and test with it on or link.rs isn't compiled. On Windows notify uses ReadDirectoryChangesW; keep the RecommendedWatcher. Don't touch CHANGELOG.md (the lead updates it) or any file outside the list. Done: one commit 'deps: notify 9, async-tungstenite 0.35, CodeQL 4.39.5; test the team agent_image accessor' that lists each API adjustment, with all verify commands and run_checks green.

## Decisions
- 2026-12-05: no spec impact: Dependency upgrades, CI pins and one test; no specified behaviour changes.

## Progress
- 2026-12-05 step 1 done: step 1 merged: foldOpenPrs01 (foldOpenPrs01) on claude-code/sonnet, merge commit 768e3643; review: This folds the remaining open PRs. notify 9 and async-tungstenite 0.35 (with tungstenite 0.30) needed no source changes: the watcher and remote code compile unchanged, and the remote-feature tests (105) and watcher tests (12) pass. The CodeQL init and analyze pins match Dependabot's SHAs exactly. The test from origin/wt/agent-coverage-agent-images was ported into the split agent_watch_tests.rs and covers the previously untested TeamRuntime::agent_image accessor. Cargo.lock has no [[patch.unused]]. Mnemo's full checks passed at 00a81d5e.
