# Capability inventory — the product areas that have no spec

Plan af28001d, step 4 ("Inventory the product areas that have no spec"). Tip under survey: `62820d03`. No code changed; this file is the step's output.

Method:

- **Plan corpus.** `.coding/plans/*.md` — 1,126 plan files. The plan format has no `Files:` line, so the count is *plan files whose text mentions the area's paths or terms*, produced by a short PowerShell script run from a scratch folder outside the checkout (the file tools refuse paths outside the project root). Patterns were tuned twice; the loose first pass inflated `llm-providers` (909 → 171) and `plan-tools` (500 → 267), so the tuned numbers are the ones below. Treat a count as "how much lead attention this area gets", not as an exact file-touch count.
- **Memory corpus.** `memory_search` over the project store (1,178 records), queries per area across `SPEC:`, `DECISION:`, `BUG:`, `HOW:` and `PLAN:` records. Every candidate requirement cites at least one record title or one archive folder; nothing here is invented.
- **Code.** `search` / `graph_search` over `src/`, `src-tauri/`, `mnemo2/src/`, plus `docs/FEATURES.md`, `README.md`, `mnemo2/README.md`, `docs/CONFIGURATION.md`, `docs/REVIEW-POLICY.md`.
- **Paths.** Every governed-file path below was `Test-Path`-checked on this tip (235 paths, 0 missing), because step 3's new `governed_files_exist_in_the_repo` test now fails a spec entry that names a dead file.
- **Archive.** 33 folders under `.coding/openspec/changes/archive/`. Every archive name cited below was read from that listing.

## The 8 existing capabilities (read first, to avoid duplicate specs)

| Capability | Requirements | Bytes | In `governed_files`? | What it already owns |
| --- | --- | --- | --- | --- |
| dispatch-routing | 16 | 12,583 | yes | kNN hint, explicit choice wins, escalate refused first, Laya removal, routing log |
| external-lead | 14 | 16,626 | yes | attach/detach of a Claude Code lead, closing helper, idle release |
| tier-ladder | 10 | 6,074 | yes | five fixed tiers, empty tiers fold, retired ids, serialized config writes, one Tiers page |
| worker-brief | 8 | 5,541 | yes | whole plan at dispatch, `plan_read`, plan-change notices |
| plan-board | 1 | 1,680 | yes | the spec-impact gate on `plan_create` / `plan_update` only |
| settings-dialog | 11 | 6,252 | **no** | the Settings dialog's page switching and closing |
| llm-trace | 5 | 3,805 | **no** | the Trace tab: what a trace row records |
| code-search | 1 | 1,387 | yes | the `search` / `search_read` walk ceiling and skipped-file note |

Two gaps visible in that table, both relevant to the writing steps:

- **`llm-trace` and `settings-dialog` have a spec but no governed files**, so the spec-impact gate can never fire for them. Step 6 should add their entries alongside the new capabilities (their real files are named in the entries below).
- **`plan-board` and `code-search` carry one requirement each** (1.7 KB and 1.4 KB) against 267 and 123 plan mentions. They are the thinnest specs of the eight — the "always very short" complaint in its purest form — and the backfill/write steps should extend them, not duplicate them.

## Proposed capabilities, in value order

Order is the tuned plan-mention count, descending, with two judgement calls noted in place (`lead-session`'s count is inflated; `agent-workers` and `remote-workers` rank low by count but are headline product areas, so they stay in).

### 1. regression-proof — 439 plans

Every defect fix ships a test that reproduces the defect, and the proof is anchored where decisions are made: the checks that justify a merge ran on the exact tip, a flaky failure is proven flaky rather than assumed, and the expensive proof (a mutation run) is asked for, never automatic. This is the policy in `agent.md` plus the machinery that records and checks it.

Governed files:
- `src-tauri/src/mnemo2/team/proof.rs`
- `src-tauri/src/mnemo2/team/proving.rs`
- `src-tauri/src/mnemo2/team/mutation_sweep.rs`
- `src/agent/step_verify.rs`
- `tests/integration/policy.rs`
- `.coding/checks.toml`

Candidate requirements:
1. **A defect fix ships a test that fails without the fix.** Source: `agent.md` ("For every defect (bug) you fix…"); archive `2026-11-29-f8088ffd-mnemo-effectiveness-cheaper-checks-flake`; `tests/integration/policy.rs`.
2. **A red-check exercises the real artifact, or a doctored copy of it.** Source: `agent.md` ratified 2027-01-11 (precedent plan f0758c0d).
3. **A red-check on a large or costly artifact runs on a gitignored doctored copy.** Source: `agent.md` (`.coding/tmp/redcheck/` deviation rule); HOW "full cargo test --workspace flakes on unrelated tests here…" (87508188).
4. **The checks recorded for a review ran on the tip being merged.** Source: `agent.md` "Mnemo2 team merge policy"; HOW "land several reviewed branches with one check run by stacking them" (1ee0e9a4).
5. **A flaky test is diagnosed, not retried into green.** Source: HOW "write tests that stay green under a loaded machine (wait on the event, not on the clock)" (f3902673); BUG "Flaky a_failing_node_backs_off_to_the_reconcile_interval: start-to-start gaps include pass time" (46791b25); HOW "diagnose rotating full-suite vitest timeouts on this machine" (4ffca4a9).
6. **Mutation runs are request-only.** Source: DECISION "The 2026-12-02 decision to make the mutation run request-only was driven by cost…" (e4ce61a1).
7. **The build is warning-free and no `#[allow(...)]` is added to silence it.** Source: `agent.md` Code style; `tests/integration/policy.rs`.

Decisions: DECISION mutation run request-only (e4ce61a1); DECISION "evidence marks a record; it barely affects its rank" (5d822aab) is adjacent (a proof pointer, not a rank lever).
Overlap: `check-runs` is *how* a command executes; `review-findings` is *what a review records*. Keep `regression-proof` about what a test proves.
Writer note: read `src-tauri/src/mnemo2/team/mutation_sweep.rs` and `quality.rs` for the current trigger — the record describes a 2026-12 decision, the code is the truth.

### 2. memory-store — 351 plans

The persistent memory: tiers (working/episodic/semantic/procedural), typed records in `.coding/knowledge/`, the SQLite store and its derived index, consolidation, strength decay, supersession/amendment, quarantine and integrity checks. A fact written once is recallable later, and a fact that is no longer true is history rather than a lost row.

Governed files:
- `src/memory/mod.rs`, `src/memory/types.rs`, `src/memory/schema.rs`, `src/memory/knowledge.rs`
- `src/memory/consolidation.rs`, `src/memory/strength.rs`, `src/memory/maintenance.rs`
- `src/memory/integrity.rs`, `src/memory/health.rs`, `src/memory/finish_capture.rs`
- `src/tool/memory/mod.rs`

Candidate requirements:
1. **Typed records are files, and the database is a rebuildable index.** Source: DECISION "knowledge-as-files for typed records (supersedes bundles)" (fae95e65); archive `2026-11-20-d3336a8a-many-mnemo-instances-on-one-machine-share` (rebuild, not repair).
2. **A knowledge file has a fixed id scheme, format and write path.** Source: `.coding/knowledge/spec/2026-08-23-knowledge-file-invariants-id-scheme-format-write.md`.
3. **Startup reconciles by delete-to-rebuild, never in-place repair.** Source: `.coding/knowledge/spec/2026-08-23-startup-reconcile-delete-to-rebuild-contract.md`.
4. **A contradicted fact is superseded, never deleted; junk and duplicates are the only deletions.** Source: tool contract (`memory_supersede`, `memory_delete`); DECISION "evidence marks a record; it barely affects its rank" (5d822aab).
5. **A semantic claim without evidence is marked unconfirmed.** Source: DECISION 5d822aab; PLAN "Memory that earns its place: measure recall, stop the noise, record how facts are known…" (3fa75e5e).
6. **Sessions consolidate into episodic summaries, and facts into semantic records.** Source: `src/memory/consolidation.rs`; PLAN 3fa75e5e.
7. **Strength decays and recall ranks by it.** Source: `src/memory/strength.rs`; REVIEW "2026-10-15-084978b3-memory-recall-overhaul-review" (2a619760).
8. **The Memory tab reports maintenance state (counts, integrity, upkeep actions).** Source: `mnemo2/src/components/MemoryView.svelte`; PLAN 3fa75e5e.
9. **The knowledge map and session primer are generated after every write.** Source: SPEC "the knowledge map, the session primer and recall_count" (092b2711).

Decisions: fae95e65, 5d822aab, 3fa75e5e.
Overlap / caution: `mnemo2/src/components/MemoryView.svelte` and `mnemo2/src/lib/memoryView.ts` are **owned by open plans 2f7266a1 and 0a63d58c**. Name them in `governed_files` only if a requirement really depends on them, and expect the writing step to read, not edit.

### 3. tool-suite — 199 plans (+45 for MCP, folded in here)

The tools an agent calls and the contract each one keeps: file tools with stale-read protection, search/read tools, git tools, `expand_result`, the contract helper, tool-result routing — plus MCP client tools and their per-server trust, since both are "a tool the model may call" and both end at the same safety and result path.

Governed files:
- `src/tool/agent/file_edit.rs`, `file_write.rs`, `read_files.rs`, `multi_edit.rs`, `edit_ops.rs`
- `src/tool/agent/read_cache.rs`, `read_registry.rs`, `convert_line_endings.rs`, `line_endings.rs`
- `src/tool/agent/search.rs`, `search_read.rs`, `find_code.rs`, `expand_result.rs`, `tool_contract.rs`, `load_tools.rs`
- `src/tool/agent/git.rs`, `git_read.rs`, `git_diff.rs`, `spawn_agent.rs`
- `src/mcp/mod.rs`, `src/mcp/tool.rs`, `src/mcp/oauth.rs`
- `src-tauri/src/mnemo2/mcp_server.rs`, `src-tauri/src/mnemo2/mcp_settings.rs`
- `src-tauri/mnemo2-app/src/mnemo2_mcp/permissions.rs`, `src-tauri/mnemo2-app/src/mnemo2_mcp/hooks.rs`
- `mnemo2/src/components/McpPage.svelte`, `mnemo2/src/lib/mcpSettings.ts`

Candidate requirements:
1. **A read mints a receipt, and an edit anchored on a stale read is refused.** Source: HOW "batched file_edit ops — read-receipt cites go stale after a line-shifting op" (007deb37); `src/tool/agent/read_registry.rs`.
2. **`file_edit` batch ops apply atomically — one failing op writes nothing.** Source: tool contract; HOW 007deb37.
3. **A tool result that is too large is archived and named, and `expand_result` retrieves it.** Source: `src/tool/agent/expand_result.rs`; PLAN "Long commands without polling: silence timeout, job tools, run_checks, neutral gate redirects" (6dd8e25f).
4. **Tool failures are truth on the wire** (a failed tool is reported as failed, with its message). Source: `.coding/knowledge/spec/2027-01-11-tool-failure-truth-on-the-wire-message-tool-is-e.md`.
5. **Tool results route to their call by id.** Source: `.coding/knowledge/spec/2026-08-25-id-correlated-tool-result-routing-git-read-memor.md`.
6. **The git tool's write subcommands (`merge`, `push`) always force approval.** Source: PLAN "Extend git tool with merge/checkout/stash/branch/push + never_auto_for" (bb2252bd); `.coding/knowledge/spec/2026-08-27-git-tool-structured-restore-subcommand-paths-sou.md`.
7. **MCP per-server trust is approval-only; a trusted server skips the prompt, nothing more.** Source: DECISION "MCP per-server trust is approval-only; health UX = lazy idle expiry + status map" (173f8cfa).
8. **MCP hooks and permissions are enforced in the app-side server, not the client.** Source: `src-tauri/mnemo2-app/src/mnemo2_mcp/permissions.rs`, `hooks.rs`; DECISION 173f8cfa.
9. **`load_tools` reveals a tool group and its schema on the next message.** Source: `src/tool/agent/load_tools.rs`.
10. **The contract helper names the next hop after a search hit.** Source: `.coding/knowledge/spec/2027-01-11-tool-contract-helper-graph-search-next-chaining.md`.

Decisions: 173f8cfa, bb2252bd, 007deb37.
Overlap: `code-search` (existing) owns the `search`/`search_read` ceiling — do not restate it; reference it. `command-safety` owns when a tool may run without asking. `agent-workers` owns MCP attach for Claude Code agents.

### 4. config-files — 185 plans

The files that hold settings, and the rules for writing them: `config.toml`, `endpoints.toml`, `mnemo2.toml`, MCP config, per-project state, the serialized write lock, the DTO the UI round-trips, and the watcher that notices a hand edit. A save must change exactly what the user changed and nothing else.

Governed files:
- `src/config/mod.rs`, `endpoints.rs`, `general.rs`, `keys.rs`, `mcp.rs`, `projects.rs`
- `src/config/settings_dto.rs`, `src/config/patch.rs`
- `src/host/config_watcher.rs`
- `src-tauri/src/mnemo2/model_settings.rs`
- `mnemo2/src/lib/settingsEngine.ts`, `settingsReload.ts`, `routingSettings.ts`
- `docs/CONFIGURATION.md`

Candidate requirements:
1. **Settings save through one path and the UI sees the saved value.** Source: SPEC "the settings save path" (`src/config/settings_dto.rs`); SPEC "Mnemo2's Models page shows only the settings Mnemo2 uses" (0f25a42a).
2. **A save replaces only what the page owns — unknown keys survive.** Source: SPEC "mnemo2.toml routing saves replace the whole [routing] table, dropping unknown keys" (7fb102d3) documents a *defect*; BUG "Settings reopen+save silently wiped configured lane targets" (663f4d68).
3. **Configuration writes are serialized (`config.write.lock`).** Source: existing `tier-ladder` requirement "Serialized configuration writes" (`.coding/openspec/config.yaml` comment, `src/config/mod.rs`).
4. **A config field carries a DTO contract fixture.** Source: HOW "a new [general.optimizer] or settings field also needs the Mnemo1 dto-get-settings contract fixture" (8c7ea1d1) — cites moved paths; read `src/config/settings_dto.rs` for the current fixture.
5. **A hand edit is picked up without a restart (watcher).** Source: `src/host/config_watcher.rs`; archive `2026-11-11-6cff7165-mnemo2-safety-page-edit-the-git-commands`.
6. **Model prices live on exactly one page.** Source: SPEC "Mnemo2 model prices are edited only on the Endpoints page" (3d055ead).
7. **Per-project state stays gitignored and never travels in git.** Source: `agent.md` Branch policy; `.coding/openspec/config.yaml` header comment.
8. **Activating a capability never wipes `governed_files`.** Source: SPEC "openspec always used capability file maps" (archive `2026-11-05-a707e9fa-openspec-always-used-capability-file-maps`); `src-tauri/src/mnemo2/specs_settings.rs` (read at writing time).

Decisions: 7fb102d3, 3d055ead, 8c7ea1d1.
Overlap: `settings-dialog` (existing) owns the dialog's own behaviour (closing, page switching); `config-files` owns persistence and file formats. This is the riskiest overlap in the list — if writers find it thin, extend `settings-dialog` instead and drop the folder. `tier-ladder` already owns the write lock and one Tiers page.

### 5. llm-providers — 171 plans

The provider clients: request shaping, SSE/stream parsing, retries and backoff, timeouts, structured output, vision, and the request statistics that later become a trace. Covers what the engine does with a model endpoint, independent of which tier is routed to it.

Governed files:
- `src/provider/mod.rs`, `stream.rs`, `trace.rs`, `anthropic.rs`, `openai.rs`, `vision.rs`, `policy.rs`, `strict.rs`
- `src/model_resolver.rs`
- `src/runtime/agent.rs`, `src/runtime/turn_resolve.rs`
- `src/agent/loop_impl.rs`, `src/agent/turn.rs`
- `src-tauri/src/mnemo2/pricing.rs`, `model_label.rs`

Candidate requirements:
1. **`request_stats` covers every request, not only successful streams.** Source: SPEC "request_stats covers errors, summarizer calls, and TTFT (R21)" (3751f957).
2. **TTFT is measured from POST-send to the first chunk.** Source: BUG "Fix TTFT anchor: measure POST-send to first chunk (L1)" (06ec7990); BUG "ttft_ms dead — anchor stamped at headers arrival, not POST-send (L1)" (fbd9f84d).
3. **A user cancel is recorded as Cancelled, not a provider error.** Source: BUG "Classify user cancels as Cancelled, not provider errors (D1)" (23d67869).
4. **Connect time, backoff and stall are attributed to "waiting"; a non-retryable error fails fast.** Source: PLAN "Attribute connect/backoff/stall to 'waiting'; fail-fast non-retryable errors" (710eacd4).
5. **The Connect bucket of an SSE provider is prefill+TTFT, not network connect.** Source: SPEC "Trace Connect phase for SSE providers is prefill+TTFT, not network connect" (7a0dfd8d).
6. **A model's completion is capped and repetition is detected.** Source: `.coding/knowledge/spec/2026-08-25-r9-max-completion-tokens-cap-r10-repetition-dete.md`.
7. **Images are parsed, announced and described through the vision model.** Source: `.coding/knowledge/spec/2026-08-27-image-parsing-announcement-visiondescribe-vision.md`.
8. **Anthropic caching is manual, with the breakpoint before the varying tail.** Source: DECISION "Anthropic automatic caching rejected — manual breakpoint before the varying tail" (be871f44).

Decisions: be871f44, 710eacd4, 3751f957.
Overlap: `llm-trace` (existing) owns what a trace row shows; `dispatch-routing` owns which tier/model is chosen; `token-economy` owns caps and compaction. Keep `llm-providers` on the wire.

### 6. backlog — 146 plans

The idea list and its dispatch path: `backlog.jsonl`, add/edit/delete with tombstones, the plan chip on an in-flight item, Run-All as one command per turn, and the rule that Run-All never checkpoints onto `main`. An idea survives restarts, and running it produces a plan, not a branch on `main`.

Governed files:
- `src/app/backlog.rs`
- `src/app/tool/workflow/backlog.rs`
- `src-tauri/src/mnemo2/backlog.rs`
- `mnemo2/src/components/BacklogSection.svelte`
- `mnemo2/src/lib/backlog.ts`
- `.coding/backlog.jsonl`

Candidate requirements:
1. **Run-All dispatch is one command per turn, with the preamble in the prompt.** Source: SPEC "Run-All dispatch is one-command-one-turn (preamble embedded in prompt)" (69c7249c); knowledge record `.coding/knowledge/spec/2026-08-24-run-all-dispatch-is-one-command-one-turn-preambl.md`.
2. **Run-All never commits a checkpoint to `main`.** Source: BUG "Run-All pre-item checkpoint commits to main — no branch guard before checkpointing" (ad81eb38).
3. **Soft deletes are tombstones, purged after 30 days; duplicate ids collapse with the first winning.** Source: HOW "A shrinking .coding/backlog.jsonl is usually the 30-day tombstone purge, not lost work" (d10adf3a).
4. **An in-flight item names its plan by title + 8-char id chip.** Source: SPEC "backlog plan chip — plan title + short id replace the raw sha headline" (2b58742d) — cites moved paths.
5. **`backlog_add` is always available through the Skill allow-list.** Source: DECISION "backlog_add rides the Skill allow-list…" (find the current id with `memory_search "backlog_add allow-list"` before writing).
6. **The backlog column is resizable and every idea has a done checkbox.** Source: SPEC "Mnemo2 Plans page has white plan cards and a resizable backlog column with done checkboxes" (39af63f1).
7. **A detail bar enriches an item before it is dispatched.** Source: REVIEW "2026-09-07-backlog-detail-bar-run-all-enrichment-review" (611a39c9).

Decisions: 69c7249c, d10adf3a.
Disagreement to settle when writing: several records cite `src-tauri/src/ipc/run_all.rs` and `src-tauri/src/ipc/backlog_cmds.rs`, both gone (`src-tauri/src/ipc/` no longer exists). The store now lives in `src-tauri/src/mnemo2/backlog.rs`. Write requirements against the current module.
Overlap: `plan-board` (existing) covers plan creation from the board; `skills` (deferred) covers the `backlog_add` allow-list.

### 7. lead-session — 195 plans (count inflated: the word "transcript" also matches worker transcripts)

The native lead's own session: prompt intake, turn execution, the event stream to the window, transcript persistence and restore after a restart or project switch, and the activity/notice surfaces around it. Reopening a project must give a lead that answers.

Governed files:
- `src-tauri/src/mnemo2/runtime.rs`, `src-tauri/src/mnemo2/team.rs`, `src-tauri/src/mnemo2/team/lead_tools.rs`
- `src-tauri/src/mnemo2/ipc.rs`
- `src/runtime/turn_resolve.rs`
- `mnemo2/src/components/LeadChat.svelte`, `Composer.svelte`, `ComposerBox.svelte`
- `mnemo2/src/lib/leadEngine.ts`, `leadState.ts`, `store.ts`

Candidate requirements:
1. **A reopened lead session answers a new prompt.** Source: BUG "Reopened Mnemo2 lead answers new prompts" (303c24d3); BUG "Mnemo2 reopened lead session ignores new prompts (pre-existing)" (e485c593).
2. **A hidden window does not replay a stale event backlog on return.** Source: BUG "Mnemo2 replayed event backlog (racing token counters) after the window was hidden" (052c7c5b).
3. **A streamed answer keeps its formatting after the turn ends.** Source: BUG "076f601e streamed answer stayed plain until the next request (fixed 0d16ab7)" (f1037448).
4. **A turn's tool cards carry timing, and a tool card's name/args are salvaged when the payload decays.** Source: `.coding/knowledge/spec/2027-01-11-tool-card-timing-duration-wall-clock-next-to-the.md`; SPEC "toolcard chip unique names, truncated args salvage".
5. **The lead's transcript is persisted and mirrored into the trace store.** Source: `.coding/knowledge/spec/2027-01-11-trace-persistence-live-mirror-append-only-histor.md`.
6. **A worker's snapshot transcript starts with the pinned System head.** Source: HOW "a worker session snapshot's transcript starts with the System head, not KICKOFF" (28ad04ca) — shared with `worker-lifecycle`.
7. **A prompt is refused while another turn runs, and the composer reflects that state.** Source: `mnemo2/src/lib/leadEngine.ts`, `Composer.svelte` (read the code when writing).

Decisions: 303c24d3, 052c7c5b.
Overlap: `external-lead` (existing) covers a Claude Code process as the lead — do not restate attach/idle rules. `llm-trace` owns the Trace tab. Needs-attention surfacing belongs to `worker-lifecycle`.

### 8. code-index — 123 plans

The code graph: what gets extracted, how it is stored, when it is rebuilt or invalidated, what the Graph/Files views show while a pass runs, and the limits (index cap, ignored paths). Search over the graph is `code-search`; this capability is the index behind it.

Governed files:
- `src/codegraph/mod.rs`, `extract.rs`, `walk.rs`, `store.rs`, `query.rs`, `watcher.rs`
- `src-tauri/src/mnemo2/graph.rs`, `graph_overview.rs`, `indexing.rs`
- `mnemo2/src/components/GraphView.svelte`
- `mnemo2/src/lib/graph.ts`, `indexingEngine.ts`

Candidate requirements:
1. **The Graph tab warns while the code index rebuilds and reloads when the pass ends.** Source: SPEC "Mnemo2's Graph tab warns while the code index rebuilds and reloads when it ends" (3e0ae894).
2. **Indexing runs in parallel waves with a reused parser.** Source: BUG "Code-graph indexing: parallel waves + parser reuse" (47c4472e).
3. **A first index shows a progress overlay on project open.** Source: `.coding/knowledge/spec/2026-08-27-indexing-progress-overlay-on-project-open-bar-co.md`.
4. **A file over the index cap is recorded as oversize rather than silently dropped.** Source: existing `code-search` requirement; `src/codegraph/walk.rs` (governed there).
5. **Symbol lookup answers with definition and callers from the graph, not from a file scan.** Source: graph tools (`graph_search`, `graph_context`, `graph_impact`); archive `2026-12-03-f62b8b5b-search-search-read-silently-skip-source-f`.
6. **The graph survives a restart and re-derives on content drift.** Source: `src/codegraph/store.rs`, `src/index_staleness.rs` (read at writing time).

Decisions: 3e0ae894, 47c4472e.
Overlap: `code-search` (existing) owns the search tools and the oversize-file note. Keep `code-index` on extraction/storage/lifecycle, and cross-reference rather than restate.

### 9. memory-search — 101 plans

Recall: the ranked `memory_search` answer, the automatic recall injected into a turn, the live index that keeps results fresh, and the rules that keep recall from growing without bound.

Governed files:
- `src/tool/memory/retrieval.rs`
- `src/memory/knowledge_index.rs`, `src/memory/indexer/knowledge.rs`, `plans.rs`, `reviews.rs`, `openspec.rs`, `backlog.rs`
- `src/host/memory_watcher.rs`
- `src/agent/recall_delta.rs`

Candidate requirements:
1. **`memory_search` refreshes live through a `.coding/` file watcher.** Source: SPEC "memory_search refreshes live through a .coding/ file watcher" (adba4b39).
2. **Recall excludes superseded and quarantined records unless asked.** Source: tool contract (`include_superseded`, `include_quarantined`); `src/tool/memory/retrieval.rs`.
3. **Mid-session lookups are gap-driven: a recall rider, not a second search.** Source: DECISION "Recall-rider vs explicit memory_search — mid-session lookups are gap-driven (final)" (5ab7f083).
4. **Recall quality is measured, not assumed.** Source: HOW "measure Mnemo's recall" (bf60fdc8); PLAN "Memory that earns its place…" (3fa75e5e).
5. **A recalled record's path/commit pointer is checked for staleness.** Source: the memory tool's own `[cites moved paths: …]` annotation; PLAN 3fa75e5e.
6. **The knowledge map is regenerated after every knowledge write and project open.** Source: SPEC "the knowledge map, the session primer and recall_count" (092b2711).
7. **Recall never re-injects a record the session dismissed.** Source: `recall_feedback` tool contract.

Decisions: 5ab7f083, 3fa75e5e, adba4b39.
Overlap: `memory-store` owns what is stored and how it is written; `memory-search` owns how it is found. `mnemo2/src/components/MemoryView.svelte` and `memoryView.ts` remain owned by plans 2f7266a1 / 0a63d58c.

### 10. token-economy — 84 plans

What keeps a turn inside the context window and what is reported as saved: the budget layer and spend caps, the compaction trigger and summarizer, output caps and shell-output filtering, and the Cost/Savings tabs that price the levers. A lever is credited only for what it really saved.

Governed files:
- `src/agent/budget.rs`
- `src/tool/agent/output_compactor.rs`, `shell_filter.rs`, `expand_result.rs`
- `src-tauri/src/mnemo2/insights.rs`, `usage.rs`, `test_budget.rs`
- `mnemo2/src/components/ContextRing.svelte`, `CostView.svelte`, `SavingsPage.svelte`
- `mnemo2/src/lib/cost.ts`, `usage.ts`, `agentUsage.ts`

Candidate requirements:
1. **A turn that stays over the summarize threshold does not re-compact unboundedly.** Source: BUG "Bound the over-threshold re-compaction loop + cross-turn re-emission guard" (84b5ed69).
2. **Idle compaction summarizes a cold conversation with the `[models.summarize]` model.** Source: SPEC "idle compaction summarizes a cold idle conversation with the [models.summarize] model" (eaf7ebcb); archive `2026-11-10-02b200ad-idle-compaction-an-idle-conversation-whos`.
3. **The compaction trigger is fill-rate only.** Source: DECISION "compaction trigger is fill-rate-only — proxy-cache ceiling removed (2027-01-25)" (f0729dd5).
4. **The budget layer enforces spend caps and pauses a plan that exceeds them.** Source: SPEC "budget layer — caps, pause gate, spend ledger, cost report" (0248873c); PLAN "Budget layer — spend caps, pause, spend ledger, per-plan cost report" (a3e02eb7).
5. **The Cost tab prices each saved token once and says what the number does not include.** Source: SPEC "how to value Mnemo2's savings levers, and what the Cost tab's numbers do not say" (e1ec7543).
6. **A lever is credited only for what it saved; a retired lever stops being listed.** Source: PLAN "Savings levers: fix two bugs, stop wasteful previews, and make the Cost tab's numbers honest" (ed7ed2a8); PLAN "Cost tab stops listing the retired delta-read and skeleton levers" (4cfd86d9).
7. **A cache break needs a hysteresis band before it is taken.** Source: BUG "R14 needs a hysteresis band before it cache-breaks" (c631b743).
8. **A model's context window and pricing come from the shared config.** Source: `src-tauri/src/mnemo2/pricing.rs`, `src/config/endpoints.rs`.

Decisions: f0729dd5, e1ec7543, 132ab957 ("Mnemo2 Cost tab shows what a re-adding lever cost, as a cost").
Overlap: `llm-providers` owns wire-level caps and TTFT; `settings-dialog` owns the Endpoints page where prices are edited; `config-files` owns the `[general.budget]` file. This capability owns enforcement and reporting.

### 11. project-lifecycle — 82 plans

Opening, creating and switching projects: the picker, scaffolding a new project (`.coding/`, `agent.md`, seeded skills, `.gitignore`/`.gitattributes`), eager store seeding, the worktree pool, and the Workbench/Start screen that shows it. Pressing Open lands in the agent UI, not in a dialog.

Governed files:
- `src/project/mod.rs`, `scaffold.rs`, `agent_md.rs`, `skills_seed.rs`, `git_ops.rs`
- `src/app/project.rs`, `src/app/scaffold.rs`, `src/app/worktrees.rs`
- `src-tauri/src/mnemo2/project.rs`, `workbench.rs`
- `mnemo2/src/components/StartScreen.svelte`, `ProjectPage.svelte`, `Workbench.svelte`
- `mnemo2/src/lib/projectEngine.ts`, `workbenchEngine.ts`

Candidate requirements:
1. **Opening an existing project lands in the agent UI.** Source: BUG "Fix open-existing-project landing on switch dialog instead of Mnemo UI" (d7fdeba3); BUG "open-existing-project silently re-shows the switch dialog when the target lacks .coding/ (fixed)" (3df28373).
2. **A new project is seeded (`.coding/`, `agent.md`, shipped skills, gitignore entries), write-if-missing.** Source: SPEC "new-project seeding — shipped skills (write-if-missing) + merged .gitignore/.gitattributes entries" (b921769a) — cites moved paths; SPEC "shipped skills seeded into new projects at init" (b26c2de5).
3. **A new project gets its memory store and code index eagerly.** Source: PLAN "New-project eager store seeding + phantom input scrollbar fix" (30f91ae9).
4. **The worktree pool is prepared and reused, and a fallback worktree exists when isolation is refused.** Source: archive `2026-11-23-4d920eec-claude-code-agents-run-in-warm-mnemo-pool`; `src-tauri/src/mnemo2/team/fallback_worktree.rs`.
5. **Project state (`.coding/mnemo2/`, caches) is never committed.** Source: `agent.md` Branch policy; `.coding/mnemo2/` self-ignoring folder.
6. **The Workbench lists open plans/workers and keeps a usable lead panel width.** Source: PLAN "Lead side panel resizes freely; Plan tab shows only open plans" (96d00b94).
7. **The project a window shows survives a restart.** Source: BUG 303c24d3 / 3df28373 (the switch dialog is the failure mode); `mnemo2/src/lib/store.ts` (read at writing time).

Decisions: d7fdeba3, 3df28373, b921769a, 30f91ae9.
Overlap: `worker-lifecycle` owns the worker pool's placement (`team/placement.rs`); `instance-host` owns the process and machine-wide sharing. Keep `project-lifecycle` on project state and seeding.

### 12. worker-lifecycle — 81 plans (+47 for mission control, folded in)

The state machine of a worker and the surface that shows it: spawn, brief, phases, notices, needs-attention, finish, ledger persistence, deletion, and the Mission Control list/row/detail panels that make all of it visible. A worker is a persisted record, not a chat tab.

Governed files:
- `src-tauri/src/mnemo2/team/record.rs`, `persistence.rs`, `spawn.rs`, `pump.rs`, `dispatch.rs`
- `src-tauri/src/mnemo2/team/escalation.rs`, `guardrails.rs`, `placement.rs`, `nudge.rs`, `deletion.rs`, `worker_session.rs`, `control.rs`
- `src-tauri/src/mnemo2/ledger.rs`
- `mnemo2/src/components/ControlRoom.svelte`, `WorkerPanel.svelte`, `WorkerRow.svelte`, `WorkerDetail.svelte`, `WorkerThread.svelte`, `TeamPeek.svelte`
- `mnemo2/src/lib/teamEngine.ts`, `teamState.ts`, `workerSelection.ts`

Candidate requirements:
1. **Mission control's worker list resyncs on every ledger save.** Source: SPEC "Mission control's worker list resyncs on every ledger save (mnemo2://team-changed)" (8bdd320b).
2. **A worker never asks the user; needs-attention surfaces in the Lead view.** Source: DECISION "Mnemo2 workers never ask the user; needs-attention surfaces in the Lead view" (f73797fd).
3. **Repeated reports are refused and the third ends the turn.** Source: SPEC "Mnemo2 refuses a worker's repeated reports and ends the turn on the third" (fc73889c).
4. **"Step landed" means `ledger::merged`, never a bare status.** Source: HOW "'step landed' in mnemo2 means ledger::merged, never bare status Merged (revert keeps the status)" (8d62b082).
5. **A worker's phases are derived, never persisted twice.** Source: `src-tauri/src/mnemo2/team/record.rs`, `pump.rs` (read at writing time); `worker-brief` spec's phase rules.
6. **A worker's checkout/ledger record is deleted with it, and deletion is recoverable only by re-dispatch.** Source: DECISION "a clean team_merge deletes the merged worker's branch with git branch -d" (3f91efd8); BUG "Finish half-removed worker checkouts on merge and delete" (7ad79a59).
7. **A stuck worker gets a nudge at the strike limit.** Source: HOW "strike nudges fire at 3, the session doom guard at 5…" (4f3b118f).
8. **The worker panel has a Plan tab with the full plan and the specs it changes.** Source: SPEC "Mnemo2 worker panel has a Plan tab with the full plan and the current specs it changes" (86a80b04).

Decisions: f73797fd, 8d62b082, 3f91efd8, 4f3b118f.
Overlap: `worker-brief` (existing) owns the plan text a worker receives; `dispatch-routing` owns tier selection; `agent-workers` owns Claude Code sessions. `worker-lifecycle` owns the record, phases and the panel.

### 13. review-findings — 60 plans

How a review is written down and how its findings are tracked: `write_review_report`, the strict reviewer surface, finding ids that close or are explicitly `wontfix`, the evidence a review carries, and the Findings/Evidence panels. A finding is closed with a reason, not with silence.

Governed files:
- `src-tauri/src/mnemo2/team/review.rs`, `findings_ledger.rs`, `audit.rs`
- `src/tool/agent/write_review_report.rs`
- `mnemo2/src/components/FindingsPanel.svelte`, `ReviewEvidence.svelte`
- `mnemo2/src/lib/review.ts`
- `docs/REVIEW-POLICY.md`

Candidate requirements:
1. **A failed reviewer call is surfaced, never swallowed.** Source: BUG "Reviewer report failures are silent — harden write_review_report + honest finish notifications (5b46674d)" (858f73f7); `.coding/knowledge/spec/2026-08-23-strict-reviewer-surface-failed-reviewer-protocol.md`.
2. **A review records unanchored pass, intent, execution, integration, test quality and residual risk.** Source: `agent.md` "Mnemo2 review evidence"; `docs/REVIEW-POLICY.md`.
3. **Every finding is closed or marked `wontfix` with a written justification before merge.** Source: `agent.md` Team merge policy; `docs/REVIEW-POLICY.md`.
4. **A chunked review report is appended, not overwritten.** Source: `.coding/knowledge/spec/2026-08-26-chunked-writes-write-review-report-mode-append-u.md`.
5. **A review pass on a fix commit invalidates the prior review and the audit tip.** Source: `agent.md` Adjudication and staleness; archive `2026-11-05-fb3abbfb-a-closing-helper-only-releases-the-lead-w`.
6. **The Findings panel shows open findings for the selected worker and their close state.** Source: `mnemo2/src/components/FindingsPanel.svelte`, `mnemo2/src/lib/review.ts` (read at writing time).
7. **The review report is committed with the code it reviews.** Source: `agent.md` "Checks on the exact commit"; archive `2026-11-29-f8088ffd-mnemo-effectiveness-cheaper-checks-flake`. (Verify against `review.rs` before writing.)

Decisions: 858f73f7, `docs/REVIEW-POLICY.md`.
Overlap: `external-lead` (existing) covers a Claude Code lead's attach/idle; `merge-gate` owns the merge decision itself. Keep `review-findings` on the review artifact.

### 14. instance-host — 60 plans

Many instances of the app on one machine sharing one host process: the instance marker, per-instance WebView2 data folders, machine-wide slots for heavy commands, the shared service that owns the memory/code indexes, the watchdog, and the Settings > Machine page. A second instance opens a working window, not a blank one.

Governed files:
- `src/host/mod.rs`, `shared_service.rs`, `machine_slots.rs`, `runtime.rs`, `startup.rs`, `maintenance.rs`
- `src-tauri/src/instance_marker.rs`, `src-tauri/src/watchdog.rs`, `src-tauri/src/webview_udf.rs`
- `src-tauri/src/mnemo2/instances.rs`, `lock_holders.rs`
- `mnemo2/src/components/InstancesPanel.svelte`, `MachinePage.svelte`
- `mnemo2/src/lib/instances.ts`

Candidate requirements:
1. **A second instance gets its own WebView2 user-data folder and a working window.** Source: BUG "Second mnemo instance shows blank white window — per-instance WebView2 user data folder" (27c7292d); archive `2026-11-20-d3336a8a-many-mnemo-instances-on-one-machine-share`.
2. **Machine-wide heavy commands wait for a slot.** Source: BUG "Fix flaky second_heavy_command_waits_for_the_slot (wait shorter than the 2 s note threshold under load)" (583db035); `src/host/machine_slots.rs`.
3. **One host process owns the rebuildable caches; instances read through it.** Source: archive `2026-11-20-d3336a8a-many-mnemo-instances-on-one-machine-share`; `src/host/shared_service.rs`.
4. **A wedged host is detected and restarted (watchdog).** Source: `src-tauri/src/watchdog.rs`; `src/host/startup.rs`.
5. **Lock holders are listed so a stuck lock names its owner.** Source: `src-tauri/src/mnemo2/lock_holders.rs`, `mnemo2/src/components/InstancesPanel.svelte`.
6. **Settings > Machine shows the slots, the host and the running instances.** Source: `mnemo2/src/components/MachinePage.svelte`, `src-tauri/src/mnemo2/instances.rs`.
7. **`sccache --start-server` is the liveness probe, not `--show-stats`.** Source: HOW "sccache --start-server is a fast idempotent liveness probe; --show-stats is not" (3deae5ed).

Decisions: 27c7292d, 3deae5ed, d3336a8a.
Overlap: none of the eight existing capabilities. `project-lifecycle` owns project state; `instance-host` owns processes and machine-wide resources.

### 15. merge-gate — 52 plans

The merge decision and its mechanics: what must be true before a worker merges into the local lead branch, the `--no-ff` merge, the auto-delete of a cleanly merged branch, the conflict halt, the merge train, and the bookkeeping records written with the merge. A merge halts on conflict and never touches `main`.

Governed files:
- `src-tauri/src/mnemo2/team/merge.rs`, `integrate.rs`, `merge_train.rs`
- `src-tauri/src/mnemo2/team/fallback_worktree.rs`, `deletion.rs`
- `src-tauri/src/mnemo2/ledger.rs`
- `mnemo2/src/components/MergeCard.svelte`
- `docs/REVIEW-POLICY.md`

Candidate requirements:
1. **A clean `team_merge` deletes the merged worker's branch.** Source: DECISION "a clean team_merge deletes the merged worker's branch with git branch -d" (3f91efd8); PLAN "A merged worker's branch is deleted automatically" (00709453).
2. **A merge halts on conflict; a stale base is never auto-rebased.** Source: DECISION "No rebase-before-merge — conflict-halt and route back"; `agent.md` Team merge policy.
3. **A stuck checkout is retried until it is gone.** Source: BUG "A merged worker's stuck checkout is retried until it is gone" (972b3f34); BUG "merged worker checkout removal is retried at every merge and app start" (53241a4c).
4. **The merge is `--no-ff` and never pushes and never merges into `main`.** Source: `.coding/knowledge/spec/2026-08-23-coding-merge-semantics-working-branch-options.md`; `agent.md` Branch policy.
5. **Merge trains skip commands no member's diff touches.** Source: PLAN "Faster check runs: per-worker checks only, lead-only and on-request commands, path-filtered trains, parallel lanes" (7c6fc048).
6. **The merge writes its bookkeeping records before the branch is frozen.** Source: BUG "merge_to_main wrote its landing records after the branch was frozen — they dangled uncommitted" (26393595).
7. **High-risk work needs a linked audit at the same tip before merge.** Source: `agent.md` "Independent audit for high risk"; `docs/REVIEW-POLICY.md`.

Decisions: 3f91efd8, 00709453; merge semantics record 2026-08-23.
Overlap: **`external-lead` (existing) has a requirement "TeamManager integrates branches into workers"** and its governed list already includes `team/merge.rs` and `team/deletion.rs`. This is the largest overlap in the list: either extend `external-lead` or write `merge-gate` and narrow `external-lead`'s requirement to the external-lead path. Decide before writing; step 3 just cleaned the map.

### 16. check-runs — 51 plans

How a check command actually runs and is recorded: the queue, the per-worker scope, the environment (no `CARGO_TARGET_DIR`, per-checkout `target`), the recorded pass against a tip, flake handling, check activity in the UI, and the lead-only/on-request split. A check is a run of a real command in the right checkout, recorded against the right commit.

Governed files:
- `src-tauri/src/mnemo2/team/check_run.rs`, `check_queue.rs`, `check_activity.rs`
- `src/tool/agent/run_checks.rs`
- `mnemo2/src/components/ChecksView.svelte`
- `.coding/checks.toml`

Candidate requirements:
1. **A worker's check run executes only the commands its project defines, in its own checkout.** Source: PLAN "Faster check runs: per-worker checks only, lead-only and on-request commands, path-filtered trains, parallel lanes" (7c6fc048); archive `2026-11-29-45986677-faster-check-runs-per-worker-checks-only`.
2. **A lead check run forgives lead bookkeeping when comparing content trees.** Source: DECISION "lead check run forgives lead bookkeeping; notice drain sends no summary; worker screenshots go in the shared g…" (29b81e32).
3. **A passing run whose files are unchanged is recorded against the tip.** Source: `run_checks` tool contract; `agent.md` Environment.
4. **`--workspace` is required, and a check that does not count says why.** Source: `agent.md` Code style; `.coding/checks.toml`.
5. **Check runs are queued, not run concurrently beyond the machine's slots.** Source: `src-tauri/src/mnemo2/team/check_queue.rs`; `src/host/machine_slots.rs` (read at writing time).
6. **Tests must stay green under load (wait on the event, not the clock).** Source: HOW "write tests that stay green under a loaded machine" (f3902673).
7. **Check activity is visible while it runs (which command, which worker).** Source: `mnemo2/src/components/ChecksView.svelte`, `src-tauri/src/mnemo2/team/check_activity.rs`.

Decisions: 7c6fc048, 29b81e32.
Overlap: `regression-proof` owns what a test proves; `merge-gate` owns the decision that needs the check. `config-files` owns the check file, not the run.

### 17. command-safety — 46 plans (+48 for shell/job tools, folded in)

What may run without asking, and what happens when a command runs long: the safety rules, the approval prompt, the git core-operation gate on both tool paths, the Safety page that edits the rule list, the long-command silence timeout, and the job tools that wait server-side instead of polling.

Governed files:
- `src/safety_rules.rs`, `src/agent/approval.rs`
- `src/tool/agent/shell.rs`, `shell_filter.rs`, `jobs.rs`
- `src-tauri/src/mnemo2/safety_settings.rs`
- `mnemo2/src/components/SafetyPage.svelte`
- `mnemo2/src/lib/safetySettings.ts`

Candidate requirements:
1. **Git core operations force an approval prompt on both the shell and git tool paths.** Source: SPEC "ShellTool now guards git core operations (command-aware never_auto_for)" (f90d211e); PLAN "Extend git tool with merge/checkout/stash/branch/push + never_auto_for" (bb2252bd).
2. **The core-operation rule list is edited on Settings > Safety.** Source: archive `2026-11-11-6cff7165-mnemo2-safety-page-edit-the-git-commands`.
3. **A long command is killed only when silent or over the hard ceiling.** Source: PLAN "Long commands without polling: silence timeout, job tools, run_checks, neutral gate redirects" (6dd8e25f); archive `2026-11-19-5b85ab61-long-commands-without-polling-silence-tim`.
4. **A job can be waited on server-side and its tail read.** Source: `src/tool/agent/jobs.rs`, PLAN 6dd8e25f.
5. **A worker cannot merge or push; the gate refuses and names the route.** Source: `agent.md` "the compiled agent git gate still applies"; `src/safety_rules.rs`.
6. **Shell output is filtered, and a filtered result keeps its errors.** Source: `src/tool/agent/shell_filter.rs`, PLAN 6dd8e25f (read at writing time).
7. **A heavy command waits for a machine slot rather than starving the machine.** Source: BUG "Fix flaky second_heavy_command_waits_for_the_slot…" (583db035) — shared with `instance-host`.

Decisions: f90d211e, bb2252bd, 6dd8e25f.
Overlap: `tool-suite` owns tool contracts; MCP trust (inside `tool-suite`) owns MCP approval; `settings-dialog` owns the dialog shell, not the rules.

### 18. plan-board-ui — 38 plans

The board surface where a person reads plans: the Plans page with white plan cards, the expandable full plan, step checkboxes that reflect the plan file, step ownership/status, the plan's Decisions and Interfaces, the worker Plan tab, and the backlog column beside it. What the user reads is the plan file, rendered honestly.

Governed files:
- `mnemo2/src/components/PlansView.svelte`, `PlanTab.svelte`, `WorkerPlanTab.svelte`
- `mnemo2/src/lib/boardEngine.ts`, `boardState.ts`, `planDocument.ts`

Candidate requirements:
1. **A plan is a white card on gray; the backlog is a resizable right column.** Source: SPEC "Mnemo2 Plans page has white plan cards and a resizable backlog column with done checkboxes" (39af63f1); PLAN "Plans page: white plan cards on gray, and a resizable backlog column with checkboxes" (018f28d3).
2. **A plan card expands to the full plan document.** Source: SPEC "Mnemo2 has a top-level Plans tab whose cards expand to the full plan" (d251bcce).
3. **A complete plan shows no open checkbox, including appended review-fix steps.** Source: BUG "Finish ticks appended review-fix steps — a Complete plan frame shows no open checkbox" (459cf7df).
4. **The Plan tab shows only open plans.** Source: PLAN "Lead side panel resizes freely; Plan tab shows only open plans" (96d00b94).
5. **The worker Plan tab shows the whole plan and the specs it changes.** Source: SPEC "Mnemo2 worker panel has a Plan tab with the full plan and the current specs it changes" (86a80b04) — shared with `worker-lifecycle`.
6. **Steps are addressed 1-indexed end to end, and plan ids are short and collision-checked.** Source: PLAN "Plan-tool reliability: 1-indexed steps, short ids, forgiving guard" (bbd6b488).

Decisions: 39af63f1, d251bcce, bbd6b488.
Overlap: `plan-board` (existing) owns the spec-impact gate on `plan_create`/`plan_update` — it governs `src/app/plan_board.rs` and the workflow tools, not these UI files, so the split is clean. Flag for the lead: the name `plan-board-ui` next to `plan-board` invites confusion; a rename to `plan-cards` is possible if the writer prefers.

### 19. agent-workers — 22 plans

A worker whose tier runs as a Claude Code agent: how the session starts, what it is given (Mnemo's read-only tools over MCP, hooks, permissions), which worktree it gets, how its transcript is watched and followed, and what happens when the local isolation is refused. Mnemo owns the record even though Claude Code owns the session.

Governed files:
- `src-tauri/src/mnemo2/claude_code.rs`
- `src-tauri/src/mnemo2/team/agent_watch.rs`, `agent_log.rs`, `placement.rs`, `fallback_worktree.rs`
- `src-tauri/mnemo2-app/src/mnemo2_mcp/serve.rs`, `instance.rs`, `quit.rs`
- `mnemo2/src/components/ClaudeCodePage.svelte`, `AgentRunTime.svelte`, `WorkerAgentLine.svelte`
- `mnemo2/src/lib/claudeCode.ts`, `workerRouting.ts`

Candidate requirements:
1. **Mnemo owns the lifecycle of a worker it hands to a Claude Code agent.** Source: SPEC "Mnemo owns the lifecycle of a worker it hands to a Claude Code agent" (aeb6f445); archive `2026-11-23-a2b8ee89-mnemo-owns-the-life-of-a-worker-it-hands`.
2. **An agent worker gets its pool through Claude Code's `WorktreeCreate` hook.** Source: SPEC "agent workers get their pool through Claude Code's WorktreeCreate hook" (b664faff); archive `2026-11-23-4d920eec-claude-code-agents-run-in-warm-mnemo-pool`.
3. **Mnemo follows an agent worker across turn ends (close point, auto-resume, `waiting_on_lead`).** Source: SPEC "Mnemo follows a Claude Code agent worker across turn ends…" (efbf0f08); archive `2026-12-01-e9cc916d-follow-a-claude-code-agent-worker-that-th`.
4. **Agent workers and audit agents use Mnemo's read-only tools and never take the lead's notices.** Source: PLAN "Let Claude Code agent workers use Mnemo's memory and code-search tools" (2051488e); archive `2026-12-01-4a17b387-let-claude-code-agent-workers-use-mnemo-s`.
5. **An agent worker's session is observable (transcript offset, live agent line).** Source: archive `2026-11-22-ca7f2177-claude-code-agent-workers-are-observable`; archive `2026-11-22-e52e0be1-the-lead-sees-and-follows-the-live-tier-s`.
6. **A tier can run as a Claude Code agent on a paired host.** Source: archive `2026-11-22-e21c4820-a-tier-can-run-as-a-claude-code-agent-opu`; PLAN "Remote workers, phase 4: Claude Code agent workers on a paired host" (56754eb3).
7. **An isolation refusal falls back to a Claude-owned worktree instead of failing the launch.** Source: BUG "Agent launches into a Mnemo pool are refused on the first try and fall back to a Claude-owned worktree" (9076e697).

Decisions: aeb6f445, b664faff, efbf0f08, 2051488e.
Overlap: **heavy, and this is why it needs a spec.** `tier-ladder` (existing) owns "a tier can run as a Claude Code agent"; `external-lead` owns Claude Code *as the lead*; `dispatch-routing` owns which tier; `worker-brief` owns what the worker is told. `agent-workers` should own only the Claude Code *session* (hooks, MCP attach, watch, placement) and cross-reference the rest. Writers must read `tier-ladder` first and drop any requirement it already states.

### 20. remote-workers — 19 plans

Workers that run on a paired host: pairing and auth, the hub in the app, the node daemon, placing a worker, syncing the repo, running checks there and merging here, link-loss state, and the Settings > Worker hosts page. The computer a worker runs on is visible and its loss is survivable.

Governed files:
- `src/remote/mod.rs`, `hub.rs`, `node.rs`, `pairing.rs`, `auth.rs`, `repo.rs`, `wire.rs`
- `src-tauri/src/mnemo2/remote_hub.rs`, `src-tauri/src/mnemo2/team/remote.rs`, `claude_node.rs`
- `src-tauri/mnemo2-app/src/node/mod.rs`, `src-tauri/mnemo2-app/src/bin/mnemo2-node.rs`
- `mnemo2/src/components/WorkerHostsPage.svelte`
- `mnemo2/src/lib/workerHosts.ts`, `workerHost.ts`

Candidate requirements:
1. **Remote workers place, sync, check and merge through the hub.** Source: SPEC "remote workers place, sync, check and merge through the hub" (fa1c09f1); archive `2026-11-25-9a2f4b67-remote-workers-phase-3-the-hub-places-mne`.
2. **Worker hosts are managed in Settings → Worker hosts through the same code as `team_hosts`.** Source: SPEC "worker hosts are managed in Settings → Worker hosts through the same code as team_hosts" (73edd617); archive `2026-11-26-e8cb5112-remote-workers-phase-5-worker-hosts-in-th`.
3. **Git-running hub→node calls wait 180 s; control calls 30 s.** Source: SPEC "hub→node calls that run git wait 180 s; control calls 30 s" (52de0dc6); BUG "Git-heavy hub→node calls time out after 30 s under load…" (c3171a91).
4. **No listener exists until the first node is paired.** Source: SPEC fa1c09f1.
5. **Host state lives behind `hub.lock` in `<config_dir>/hub`.** Source: SPEC fa1c09f1.
6. **A live remote worker's node branch survives until its check run completes.** Source: BUG "A live remote worker's node branch disappears before its check run" (3397e7c3).
7. **A host that is away is shown as away, and its workers are not lost.** Source: PLAN "Remote workers, phase 5: Worker hosts in the app (settings, pairing, host badges, link-loss states, docs)" (6e1226c6); archive `2026-11-26-5e64ccd5-remote-workers-phase-4-claude-code-agent`.

Decisions: fa1c09f1, 73edd617, 52de0dc6.
Overlap: `agent-workers` owns the Claude Code session on a host; `instance-host` owns local machine-wide sharing; `merge-gate` owns the merge once a remote branch is fetched.

## Overlaps with the 8 existing capabilities (summary)

| Proposed | Touches | How to split it |
| --- | --- | --- |
| regression-proof | check-runs, review-findings | proof of a fix vs. command execution vs. review artifact |
| memory-store / memory-search | — | no existing capability covers memory |
| tool-suite | code-search, command-safety | code-search keeps the walk ceiling; tool-suite references it |
| config-files | settings-dialog, tier-ladder | settings-dialog keeps dialog behaviour; tier-ladder keeps the write lock |
| llm-providers | llm-trace, dispatch-routing, token-economy | provider on the wire; trace shows it; routing picks it; economy caps it |
| backlog | plan-board, skills (deferred) | plan-board keeps the gate; backlog keeps the idea list and Run-All |
| lead-session | external-lead, llm-trace | native lead session vs. Claude Code lead vs. trace rows |
| code-index | code-search | index lifecycle vs. search tools |
| token-economy | llm-trace, settings-dialog, config-files | enforcement and reporting, not pricing pages |
| project-lifecycle | worker-lifecycle, instance-host | project state/seeding vs. worker pool vs. machine process |
| worker-lifecycle | worker-brief, dispatch-routing, agent-workers | record/phases/panel vs. brief text vs. tier choice vs. Claude session |
| review-findings | external-lead, merge-gate | review artifact vs. attach rules vs. the merge decision |
| merge-gate | **external-lead** (largest) | external-lead already claims "TeamManager integrates branches into workers" — decide: extend it, or write merge-gate and narrow that requirement |
| check-runs | regression-proof, merge-gate | execution vs. proof vs. decision |
| command-safety | tool-suite, settings-dialog | rules/prompts/timeouts vs. tool contracts vs. dialog shell |
| plan-board-ui | plan-board | UI files are disjoint from plan-board's governed files; consider renaming to `plan-cards` |
| agent-workers | **tier-ladder, external-lead, dispatch-routing, worker-brief** | session mechanics only; drop anything tier-ladder already states |
| remote-workers | agent-workers, instance-host, merge-gate | hub/node/placement vs. session vs. local process vs. merge |
| instance-host | project-lifecycle | processes and slots vs. project state |

Also worth adding to `governed_files` while writing: **`llm-trace` and `settings-dialog` have no entry today**, so their specs never trigger the gate.

## Where memory and code disagree (check these while writing)

1. **Moved paths.** Memory records for backlog/Run-All cite `src-tauri/src/ipc/run_all.rs`, `src-tauri/src/ipc/backlog_cmds.rs` and `src-tauri/src/ipc/settings.rs`; `src-tauri/src/ipc/` does not exist on this tip. The store lives in `src-tauri/src/mnemo2/backlog.rs`; settings in `src/config/`. Records also cite `src/skill/mod.rs`, which has moved to `src/app/skill/` (that path exists). The memory tool annotates these as `[cites moved paths: …]` — treat the annotation as "the pointer is stale, the gist may still be true".
2. **`governed_files` covers 6 of the 8 specs.** `llm-trace` and `settings-dialog` are missing, so the gate cannot fire for them.
3. **The archive is thin relative to the plan corpus: 33 archived changes against 1,126 plans.** A History line can only link an archive folder where one exists. Several of the eight capabilities do have one (`code-search` → `2026-12-03-f62b8b5b-…`, `plan-board` → `2026-11-05-a707e9fa-…`, `settings-dialog` → `2026-11-05-5aac2023-…` and `2026-11-05-9adee90a-…`, `llm-trace` → `2026-11-05-fdc334b4-…`, `dispatch-routing` → `2026-11-05-c74b1987-…`, `worker-brief` → `2026-11-05-3d329719-…`), but many individual requirements have none. **Risk for the acceptance scenario "Every requirement in the pre-existing specs has a History block whose links resolve to existing archive folders":** the writer must either cite the plan id without a link where no archive exists, or the format must allow a History line without a link. Flagged to the lead.
4. **The `plan-board` spec and the plan corpus disagree in size.** 267 plans mention plan authoring; `plan-board/spec.md` has one requirement and 1.7 KB, and its governed files cover only `src/app/plan_board.rs` + `src/app/openspec/*`. `code-search` is the same story (1 requirement, 1.4 KB).
5. **Team tests are mid-split.** `src-tauri/src/mnemo2/team/tests.rs` still exists (plan 7aecac3f) alongside 17 topic files under `team/tests/`. Any new capability that governs team behaviour should keep governing both `team/tests.rs` and `team/tests/*_tests.rs`, or the gate stops firing when the split lands.
6. **Mutation runs.** DECISION e4ce61a1 says the mutation run is request-only (cost: ~1–1.5 h CPU per tip). `mutation_sweep.rs` and `quality.rs` still exist; the writer should state the trigger from the code, not from the record.

## Deferred candidates (real areas, kept out of the 20 for size)

- **`settings-pages`** — Settings pages beyond the dialog shell (Endpoints, Models, Savings, Specs). Folded into `config-files` + `settings-dialog`; prices already spec'd in `settings-dialog`.
- **`skills`** — shipped skills, `enter_skill`, the allow-list (`src/app/tool/workflow/skill.rs`, `mnemo2/src/lib/slash.ts`; SPEC "shipped skills seeded into new projects at init" b26c2de5; DECISION "backlog_add rides the Skill allow-list"). 24 plans.
- **`git-tools`** — folded into `tool-suite` (git tool, restore, `never_auto_for`).
- **`browser-pane`** — the Windows-only WebView2 browser pane and its tools (BUG "agent can't drive the visible Browser tab in Complete/Planning" 31103faa; BUG "offscreen_browser_screenshot preview missing" bb59b127). 42 plans; Windows-only by design, so it needs a `cfg(windows)` note in the spec.
- **`images-vision`** — image attach, lightbox, vision describe (`2026-08-27-image-parsing-announcement-visiondescribe-vision.md`; `attachImages.ts`, `ToolImages.svelte`). Its provider half is in `llm-providers`; the UI half is deferred.
- **`quality-eval`** — effectiveness measurement: mutation, recall scoring, route eval (`quality.rs`, `memory_eval.rs`, `route_eval.rs`, `QualityView.svelte`; HOW "measure Mnemo's tier routing against proven tiers" 7b043021; HOW "measure Mnemo's recall" bf60fdc8). The policy half is in `regression-proof`.
- **`updates`** — auto-update and the restart banner (SPEC "Mnemo2 auto-update — how installed builds update and what a release needs" 24f218d6; DECISION "updates.rs refactor completed" 92bd3fd9). 11 plans.
- **`steering`** — tool-result nudges and the create-plan recall rider (DECISION "steering layer — tool-result nudges + create_plan recall rider over grep habits" c8ddb1f2; SPEC "search optimization round: literal-tip steering" e446f80c). 128 plan mentions, but it is a policy over tools already covered; write it after the tool capabilities settle.
- **`plan-authoring` — deliberately not a new capability.** 267 plans mention `create_plan`/`update_plan`; that is the existing `plan-board` capability's territory (the spec-impact gate, and this plan's own step 1–2 requirements). Extend `plan-board` rather than create a competing folder.

## Batches (writing order, 3–4 capabilities each)

- **Batch 1 — the substrate everything else cites:** `regression-proof`, `memory-store`, `tool-suite`, `code-index`.
  Rationale: highest plan counts (439/351/199/123) and the most existing memory records per topic, so the most raw material per spec; `tool-suite` also settles the tool vocabulary the later specs use.
- **Batch 2 — the plan and the project surface:** `plan-board-ui`, `backlog`, `config-files`, `project-lifecycle`.
  Rationale: the user-facing plan/idea/config/project loop; `backlog` and `config-files` carry live defects (Run-All `main` checkpoint, routing-table wipe) whose requirements are already written down.
- **Batch 3 — the worker loop:** `worker-lifecycle`, `check-runs`, `merge-gate`, `review-findings`.
  Rationale: one story end to end (record → checks → review → merge); write `review-findings` before `merge-gate` if a single writer does them, so the merge requirements can cite review evidence.
- **Batch 4 — sessions and safety:** `lead-session`, `llm-providers`, `command-safety`, `memory-search`.
  Rationale: what a turn is (prompt in, provider out, tools allowed) and how memory is found; `memory-search` pairs with `memory-store` but is small enough to land here.
- **Batch 5 — economy, hosts and remote:** `token-economy`, `instance-host`, `agent-workers`, `remote-workers`.
  Rationale: the thinnest areas and the two lowest plan counts; they lean on vocabulary from batches 1–4 (`worker-lifecycle`, `tool-suite`, `merge-gate`) and are best written last.
