# Plan: Claude Code agent workers show real time, tokens and cost, all computed without an LLM

## Goal
Every Claude Code agent worker and audit in Mission Control and team_status shows how long it has run, when it last acted, its token usage split into input, output, cache read and cache write, and its cost in dollars. All of it is computed by Mnemo from the agent's transcript and a built-in Claude price table, with no LLM. Mnemo-model workers keep their existing cost.

## Kind
implementation

## Context
Why: the user (2026-11-28) noticed that Opus agent workers show "working" with 0s elapsed forever. team_status reports only one cumulative `tokens` number (for example 47.2 M for the merge-train worker, mostly cache reads re-counted every turn) and `cost_micros: null`. Deepseek workers already have cost_micros. Mnemo already reads each agent transcript (agent-<id>.jsonl) in src-tauri/src/mnemo2/team/agent_watch.rs: the usage loop at ~590 sums input_tokens, output_tokens, cache_read_input_tokens and cache_creation_input_tokens into one Observed.tokens. It knows last_activity_ms. Every assistant line carries `message.model` (for example claude-opus-5-5) and `timestamp`.

Pricing: src-tauri/src/mnemo2/pricing.rs has usage_model_key, price_lookup_key and cost_micros, driven by mnemo::config::PricingEntry (TeamRuntimeOptions.pricing, from Settings). The Claude Code tiers (claude-code/opus, claude-code/sonnet) have no price entries, so their cost is null. Claude prices are public. Ship a built-in table for the Claude models Claude Code uses, keyed by model id family:
- Opus 5.5, Sonnet 5.5, Haiku 5.5, plus earlier families seen in transcripts;
- for each: $/MTok input, output, cache write (5-minute) and cache read.
Take the numbers from Anthropic's official pricing page (https://docs.anthropic.com/en/docs/about-claude/pricing or the claude.com pricing page) at implementation time. Put the source URL and the date in a comment. Do not guess; if a model is missing there, leave it out, and its cost shows as unknown. A user PricingEntry for the same model overrides the built-in price.

Frontend: mnemo2/src/components/WorkerDetail.svelte shows `{worker.tokens} cumulative tokens · {worker.turns} completed turns · {worker.elapsed || "—"}` at ~275, and the status chip at ~153/197. WorkerAgentLine.svelte uses formatAgo from lib/elapsed. ElapsedTime is an existing component. The worker DTO comes from team_status / the Mission Control worker snapshot.

Constraints:
- No LLM calls; parse transcripts only.
- Incremental reads: agent_watch already tails the transcript in chunks, so extend that pass and never re-read whole files.
- Never block team locks on transcript IO.
- The crate denies warnings; macOS builds.
- Tests listen on loopback only; fixtures go under target/.
- Workers run targeted tests only: Rust (cargo test -p mnemo-app --features mnemo2 --lib agent_watch pricing) and frontend (npx vitest run on the touched component tests from mnemo2/).

## Acceptance scenarios
- A running Opus agent worker in Mission Control shows a ticking elapsed time and its last activity instead of '0s'.
- team_status shows an agent worker's input, output, cache read and cache write tokens and a dollar cost computed from the Claude price table.
- A model with no known price shows 'cost unknown' rather than $0.

## Steps
- [x] 1. **Agent usage, cost and time from the transcript, shown in team_status and Mission Control.** Files: - src-tauri/src/mnemo2/team/agent_watch.rs (Observed, the usage loop ~590, the agent summary JSON ~90) - src-tauri/src/mnemo2/pricing.rs (a built-in Claude price table and its lookup) - the worker DTO/serializer that feeds team_status and the Mission Control worker snapshot - mnemo2/src/components/WorkerDetail.svelte, WorkerAgentLine.svelte and the worker list/row component that shows the status chip and elapsed time - their tests Rules: (1) Observed keeps separate u64 sums: input_tokens, output_tokens, cache_read_tokens and cache_write_tokens. Keep the existing `tokens` total for compatibility. Also keep a per-model map of the same four sums keyed by message.model, so a mixed-model transcript prices correctly. Count each assistant message once: Claude Code writes one line per content block with the same message.id and usage, so dedupe by message.id. Check the transcript shape and say what you found. (2) started_ms = the first transcript line's timestamp in the current run (respect the existing run floor); last_activity_ms already exists. (3) cost_micros for an agent worker = the sum over models of the four sums times the price table's per-token price. A user PricingEntry for that model id overrides the built-in price. A model without a price makes the cost null, never zero, with a note naming the unpriced model. (4) The built-in table covers Claude Opus, Sonnet and Haiku (current and earlier families as on Anthropic's official pricing page). Take the prices from that page at implementation time, cite the URL and date in a comment, and never invent a number. (5) team_status `agent` objects gain input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, started_ms and cost_micros (also set on the worker's own cost_micros, as deepseek workers have). Audits get the same. (6) Mission Control shows a running agent worker's live elapsed time (ElapsedTime from started_ms) and 'last activity N ago' (from last_activity_ms) instead of '0s'. A finished one shows its total run time. The usage line shows 'in X · out Y · cache read Z · cache write W tokens · $C' with compact numbers (1.2 M), and 'cost unknown (<model> not priced)' when null. Traps: - Transcripts can be hundreds of MB; extend the existing incremental tail, never re-read the file. - Restart and resume must not double count: persist the sums the same way tokens is handled today, or recompute from the run floor consistently. - Keep IO out of team locks. Tests: - usage_sums_split_by_kind_and_dedupe_by_message_id (a fixture transcript with two content-block lines sharing one message id) - agent_cost_uses_the_builtin_claude_price_and_user_override_wins - an_unpriced_model_gives_null_cost_with_a_note - agent_started_ms_is_the_first_line_of_the_current_run - frontend: a running agent worker shows a ticking elapsed time and 'last activity' instead of 0s; the usage line formats tokens and cost; null cost shows 'cost unknown' Verify with targeted tests only. Done: tests pass, clippy and npm run check are clean, and one break (no dedupe) turns the first test red.

## Decisions
- 2026-11-28: no spec impact: Adds display fields (elapsed time, token breakdown, cost) for agent workers; no specified lifecycle behaviour changes.

## Progress
- 2026-11-28 step 1 done: step 1 merged: agentCost01 (agentCost01) on claude-code/opus, merge commit 8fdaceab; review: Agent usage, cost and time work as specified: - Transcript usage is deduped by message.id and split into input, output, cache read, 5-minute cache write and 1-hour cache write, per model. - A built-in Claude price table taken from the official page (2026-11-28), with Haiku 5.5's long-prompt tier and 1h cache writes priced separately; a user [[pricing]] row overrides it. - agent_cost_micros is stored apart from the Mnemo-session cost_micros, and total_cost_micros sums them. - team_status and Mission Control show the split, the cost or 'cost unknown', a live elapsed time with last activity, and the frozen total once finished.
