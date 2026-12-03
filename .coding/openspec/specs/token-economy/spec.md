# Token economy

## Purpose
What keeps a turn inside the context window and what the product reports as saved: the fill-rate compaction trigger and its raise ladder, idle compaction, the bounds on a tool result and on a command's output, the spend caps that pause a plan, and the Cost and Savings surfaces that price each lever. `llm-trace` owns what one call's trace row shows, `settings-dialog` and `config-files` own where the prices, the window sizes and the optimizer switches live, `llm-providers` owns the wire-level caps, and `memory-search` owns the recall delta — this capability owns what Mnemo does with the tokens a turn spends and what it may claim to have saved.

## Requirements

### Requirement: A conversation is compacted at a fill-rate threshold
When a conversation's used tokens reach the configured fill rate of the model's context window (`summarize_at_fill_rate`), the context manager SHALL summarize the oldest turns into one system message and keep the most recent turns and the system prompt verbatim. A conversation below the threshold SHALL NOT be compacted. The trigger MUST be the fill-rate product alone; no absolute token ceiling MAY cap it. The window-fill ring the lead sees SHALL show the same fill rate the trigger uses.

**Why:** A real task grows past the window within a handful of turns, so the question is not whether to compact but when. The fill rate is the only dial a small-window and a large-window model share: the same fraction of usable context leaves the same working room, while an absolute token number means something different on every model. An earlier absolute ceiling (the `min(product, ceiling − 32 768)` cap) and a proxy-cache ceiling were removed because they fired before the window was the binding constraint and made compaction depend on an unrelated cache setting. Summarizing the oldest turns and keeping the recent tail verbatim is what lets the turn continue without losing the thread of the work.

**Decisions:**
- The trigger is the fill-rate product only: the `min(product, ceiling − 32 768)` cap and the proxy-cache ceiling were removed (DECISION f0729dd5, plan 842c1a70; src/agent/context.rs:321-340).
- Compaction is a hybrid sliding window plus summary: the oldest turns become one summary system message, the recent tail and the system prompt stay verbatim (src/agent/context.rs:5-14).
- The manual Compact action and the window-fill ring read the same threshold (mnemo2/src/components/ContextRing.svelte).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `ContextManager` and its fill-rate trigger in `src/agent/context.rs`, DECISION f0729dd5, and the window-fill ring in `mnemo2/src/components/ContextRing.svelte`

#### Scenario: A conversation crosses the fill rate
- **WHEN** a conversation's used tokens reach `summarize_at_fill_rate` times the model's window
- **THEN** the oldest turns are summarized into one system message
- **AND** the most recent turns and the system prompt stay verbatim

#### Scenario: A conversation below the fill rate
- **WHEN** the used tokens stay below the fill-rate threshold
- **THEN** no summarizer call is made and the transcript is unchanged

#### Scenario: Two windows, one fill rate
- **WHEN** the same fill rate is configured for a small-window and a large-window model
- **THEN** each conversation compacts at its own fraction of its own window

### Requirement: A compaction raises its ceiling and never loops
When a compaction pass leaves the conversation at or over the trigger, the context manager SHALL raise the effective limit by one 10% step for the rest of the session, at most ten steps and never above the model's window minus the output headroom. The raise SHALL reset as soon as a compaction fits the un-raised trigger, and SHALL be kept while only the raise makes the result fit. When neither the step budget nor the window leaves room, the caller's bounded abort SHALL remain in charge, and a turn MUST NOT re-run compaction on the same result without bound.

**Why:** A kept-verbatim tail can dominate the compacted conversation, so the summarizer can return a legitimate summary that is still at or over the threshold. That result used to trigger compaction on every following iteration until the bounded abort fired, killing a turn whose summary was already on disk. A hard abort would throw away a turn for having a large tail, which is exactly the case compaction exists to survive; the +10% ladder is the lever in between, and it stays honest because the provider's window remains a hard ceiling. Announcing the raise in the transcript keeps a silently changing limit visible to the user and to later diagnosis.

**Decisions:**
- Each failed pass raises the effective limit by one 10% step, at most ten steps, capped at the model's window minus the output headroom (src/agent/context.rs:149-170, 336-414).
- The raise is kept while it is load-bearing and cleared when a pass fits the un-raised trigger (src/agent/context.rs:383-397).
- The transcript carries a note naming the raise, its factor and its limit (src/agent/context.rs:232-240).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `CompactionRaise`, `compaction_fit` and `raise_cap` in `src/agent/context.rs`, BUG 84b5ed69

#### Scenario: A pass that still does not fit
- **WHEN** a compaction pass returns a result at or over the trigger and the ladder has room
- **THEN** the next trigger check runs against a limit raised by one 10% step
- **AND** the transcript carries a note naming the new limit and that it resets

#### Scenario: The ladder runs out
- **WHEN** the tenth step is applied and the result is still over
- **THEN** no further step is taken and the caller's bounded abort applies

#### Scenario: A later pass fits
- **WHEN** a later compaction fits the un-raised trigger
- **THEN** the raise is cleared and the session returns to the base threshold

### Requirement: An idle conversation is compacted with the summarize model
When a conversation has been idle for the configured cache lifetime and holds more than a small conversation, the runtime SHALL compact it with the dedicated `[models.summarize]` model, once per idle spell, and record an `idle_compaction` savings row. It MUST NOT run while the optimizer switch is off, on a subagent, or when no dedicated summarizer is configured. A prompt that arrives during the pass SHALL run an ordinary turn on the original conversation, and a `/new` or history export SHALL be answered.

**Why:** An idle conversation's prompt cache expires anyway, so an idle minute is the one moment a summarization call costs no cache hits and leaves the next turn with a smaller conversation. Doing it with a dedicated summarizer keeps the turn model's tokens for the turn itself; doing it with the turn model would spend the same budget the compaction is meant to protect. Running it once per idle spell, never on a subagent, and skipping small conversations keeps the lever from paying more than it saves.

**Decisions:**
- Idle compaction is a `[general.optimizer]` switch, on by default, and needs a dedicated `[models.summarize]` model; without one it does not run (src/config/general.rs:555, 601, 620; src/runtime/agent.rs:1664-1730).
- The pass waits for the cache lifetime, runs once per idle spell, skips small conversations and subagents, and records an `idle_compaction` savings row (src/runtime/agent.rs:198-205, 1664-1730).
- A prompt that arrives mid-pass runs a turn on the original conversation (src/runtime/agent.rs:1646, 1715-1724).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `idle_compaction_deadline` and `run_idle_compaction` in `src/runtime/agent.rs` and the `[general.optimizer]` switch in `src/config/general.rs`; SPEC eaf7ebcb, plan 02b200ad

#### Scenario: A cold conversation
- **WHEN** a conversation has been idle past the cache lifetime with more than a small transcript
- **THEN** it is compacted with the `[models.summarize]` model
- **AND** an `idle_compaction` savings row records the tokens before and after

#### Scenario: No dedicated summarizer
- **WHEN** no `[models.summarize]` model is configured or the switch is off
- **THEN** idle compaction does not run

#### Scenario: A prompt arrives during the pass
- **WHEN** the user prompts while idle compaction is running
- **THEN** the turn runs on the original conversation

### Requirement: A tool result is capped as it enters the conversation
A tool result SHALL be capped as it enters the conversation, and a later compaction pass SHALL be able to cut old results back further without touching the results still inside the keep window. The cap and the hysteresis pass SHALL run before the result is summarized, never instead of it, and the full result SHALL remain reachable through the archive the tool surface names.

**Why:** One build log, file dump or test report can be hundreds of kilobytes, and every later turn pays for it again because the transcript holds the text. Capping at the entry point bounds every later turn at once. Cutting results unconditionally would churn the prompt cache on every pass and would remove context the model is still using; the hysteresis high-water mark cuts back only what has already fallen out of the keep window, so a turn's recent evidence survives.

**Decisions:**
- A tool result is capped at 100 000 characters as it enters, and an aggressive compaction pass caps every old result at 2 000 (src/agent/context.rs:917, 1037).
- The hysteresis pass cuts only results that fell out of the keep window (src/agent/context.rs:1134-1185).
- The uncapped text stays reachable through the tool-suite archive, so the cap costs no information (tool-suite).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `TOOL_RESULT_MAX_CHARS` and the hysteresis pass in `src/agent/context.rs`

#### Scenario: An oversized result
- **WHEN** a tool result exceeds the per-result cap
- **THEN** the conversation receives the capped text
- **AND** the archive the result names still holds the full text

#### Scenario: Results inside the keep window
- **WHEN** a compaction pass runs while recent results are still inside the keep window
- **THEN** those results are left intact and only older results are cut back

#### Scenario: The result still exceeds the sendable budget
- **WHEN** the capped and summarized conversation still exceeds the model's sendable budget
- **THEN** the oldest turns are dropped and an open final tool batch is kept intact

### Requirement: A command's output is filtered and a filtered result keeps its errors
For a known command family, the shell tool SHALL filter stdout and stderr before the result reaches the model: strip ANSI escapes, normalize lines, drop only whitelisted noise lines, apply the user's `[shell_filter]` override, and dedup consecutive identical lines. A line carrying an error marker MUST NOT be dropped by a handler, an override or dedup; the single structural exception is a line a built-in handler identifies as a passing test. An unknown command SHALL pass through with the generic pipeline only, and the raw unfiltered output SHALL stay in the tool result's `data` field. The semantic compactor SHALL run only when enabled and only for a known family whose filtered output still exceeds `compress_min_chars`.

**Why:** Plan-step commands print hundreds of noise lines — `Compiling…`, passing test lines, asset tables — that would otherwise be paid for again on every following turn. A filter that guesses what to drop eventually hides the one line that explains a failure, so the built-ins drop only well-known noise and error-marked lines are never dropped; a passing-test line asserting success can never be a failure, which is why it is the one exception. Keeping the raw output in `data` means filtering shapes the result the model reads without changing what the tool actually returned.

**Decisions:**
- Whitelist-drop only: handlers remove known noise and never drop what they do not recognize, and error-marked lines are never dropped, with passing-test lines the single structural exception (src/tool/agent/shell_filter.rs:14-43).
- The raw unfiltered output stays in the tool result's `data` field and command execution is unaffected (src/tool/agent/shell_filter.rs:42-43).
- Semantic compression is a second, default-off layer for a known family whose already-filtered output still exceeds `compress_min_chars` (src/tool/agent/output_compactor.rs:5-12).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `filter_output` and `is_error_line` in `src/tool/agent/shell_filter.rs` and the default-off compactor in `src/tool/agent/output_compactor.rs`

#### Scenario: A failing build
- **WHEN** a filtered command fails and prints an error-marked line
- **THEN** the line is present in the filtered result

#### Scenario: A passing test whose name contains an error word
- **WHEN** a built-in handler recognizes a line as a passing test whose name contains `error`
- **THEN** the line may be dropped, because it structurally asserts success

#### Scenario: An unknown command
- **WHEN** the command has no built-in handler and no override
- **THEN** only ANSI stripping, progress/spinner removal and dedup apply, and no content lines are removed

#### Scenario: The compactor is off
- **WHEN** semantic compression is not enabled
- **THEN** only the deterministic filter shapes the output

### Requirement: The budget layer caps a plan's spend and pauses it
The agent loop SHALL count every request's tokens, escalations and per-step retries against the plan in progress, and when the plan's token cap, escalation cap or per-step retry cap is reached the harness SHALL pause at the plan-step boundary and ask the human with the real numbers. The model MUST NOT raise or ignore a cap; only the human's answer MAY continue the plan with a doubled cap for that plan. A different plan SHALL reset every counter, and `finish` SHALL append the per-plan cost report built from the recorded spend rows.

**Why:** An escalation or retry loop can spend a plan's budget in minutes, and a cap the model can talk its way around is not a cap. The plan-step boundary is the only point where the question is meaningful: it is where the work can be reconsidered, so a reached cap pauses instead of aborting and the human decides. Pausing with the real numbers is also what makes the cost report trustworthy later, because the report is built from the same rows that tripped the gate.

**Decisions:**
- The gate runs at the plan-step boundary and a reached cap PAUSES rather than aborts; the human may continue with a doubled cap for that plan (src/agent/budget.rs:5-20).
- A different plan id resets every counter, including a bypass and the doubled caps (src/agent/budget.rs:91-102).
- The cost report lists what was spent and deliberately has no "vs single-model baseline" column (src/agent/budget.rs:269-277).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `PlanSpend`, `CapKind` and `cost_report` in `src/agent/budget.rs`; SPEC 0248873c, plan a3e02eb7

#### Scenario: The token cap is reached
- **WHEN** a plan's spend reaches its effective token cap at a step boundary
- **THEN** the harness pauses and asks the human, citing the spent tokens and the cap

#### Scenario: The human continues
- **WHEN** the human answers "continue" to a cap pause
- **THEN** the plan continues with a doubled cap for that plan only

#### Scenario: A new plan starts
- **WHEN** the agent loop moves to a different plan id
- **THEN** every spend counter, the bypass and any doubled cap are reset

#### Scenario: The plan finishes
- **WHEN** a plan finishes
- **THEN** its cost report lists the tokens per lane, the retries, the escalations with their reasons, the checks and the cache hits

### Requirement: The Cost tab prices each saved token once, and a lever earns credit only for what it saved
The Cost tab SHALL price the durable per-model usage ledger against the configured `[[pricing]]` rows, with the shared vendor-default fallback, and SHALL report a model it cannot price instead of showing a `$0.00` estimate. It SHALL show the project's per-model rows and a per-day spend series. A savings figure SHALL be computed from the recorded lever rows only: a lever is credited the tokens it saved, a re-adding lever's cost SHALL be shown as a cost, and a lever that has been retired MUST NOT be listed.

**Why:** A savings number nobody can defend is worse than no number: it makes every later claim about the optimizer suspect. Pricing the token ledger once per saved token, at the project's blended uncached rate, is the only arithmetic the ledger can actually support, and saying what the number does not include is part of the figure. Crediting a lever for tokens it did not save — or keeping a retired lever on the list because its number looked good — teaches the user to distrust the whole page, so a lever earns credit only for the rows it recorded.

**Decisions:**
- Each saved token is priced once at the project's blended uncached rate, and the tab states what the number does not include (SPEC e1ec7543).
- A re-adding lever shows what it cost as a cost, and the retired delta-read and skeleton levers are no longer listed (PLAN ed7ed2a8, PLAN 4cfd86d9).
- Dollar figures are micro-USD, rounded once, and `None` when no price covers the traffic, so the UI can flag a partial estimate (src-tauri/src/mnemo2/insights.rs:30-33).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · `insights_cost` and the savings report in `src-tauri/src/mnemo2/insights.rs`, the ledger in `src-tauri/src/mnemo2/usage.rs`, `CostView.svelte`/`SavingsPage.svelte` and `mnemo2/src/lib/{cost,usage,agentUsage}.ts`; SPEC e1ec7543, PLANs ed7ed2a8 and 4cfd86d9

#### Scenario: An unpriced model
- **WHEN** a model has recorded usage but no configured or vendor-default price
- **THEN** it is listed as unpriced and no `$0.00` estimate is shown for it

#### Scenario: A re-adding lever
- **WHEN** a lever's events re-added tokens rather than saving them
- **THEN** the tab shows what the lever cost, not only what it saved

#### Scenario: A retired lever
- **WHEN** a lever has been retired
- **THEN** it no longer appears in the savings list
