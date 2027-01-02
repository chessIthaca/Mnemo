# Tool suite

## Purpose
The tools an agent calls and the contract each one keeps: file tools with stale-read protection and atomic batches, search and read tools, the git tool's approval rules, `expand_result`, the contract helper, tool-result routing and failure truth — plus MCP client tools and the app-side Claude Code server that serves them, since both are "a tool the model may call" and both end at the same safety and result path. `code-search` owns the search tools and their size ceiling, `command-safety` owns when a tool may run without asking and `agent-workers` owns MCP attach for a Claude Code agent worker; this capability owns what a tool call promises.

## Requirements

### Requirement: A read mints a receipt and an edit on a stale read is refused
Every successful `read_files` SHALL mint a receipt naming the sandbox-validated path, the first line served and a hash per served line. An edit citing `{from_read, lines}` SHALL be applied only when the receipt exists, names the same path, covers the cited range and every current line in that range still hashes to what the read served. A write through the file tools SHALL shift the live receipts of that path so a citation below the edit stays valid; a write made outside the file tools SHALL leave the receipt to drift. A failed receipt check SHALL fail hard and ask for a fresh read, never apply anyway.

**Why:** A model's context is a snapshot, and by the time an edit arrives the file may have moved under it — another worker's change, a formatter, a hook. Applying the edit "wherever the text is now" is how a change lands in the wrong function or duplicates a line; refusing it costs one re-read. The receipt is the only anchor that survives compaction, because it names lines and hashes instead of copying bytes.

**Decisions:**
- Receipts are minted per read and validated per cite; line-shifting writes through the file tools shift them, a shell write drifts them (src/tool/agent/read_registry.rs; HOW 007deb37).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · HOW 007deb37 and src/tool/agent/read_registry.rs

#### Scenario: A stale citation
- **WHEN** an edit cites a receipt whose lines changed since the read
- **THEN** the edit is refused and the result asks for a fresh read
- **AND** no byte of the file is written

#### Scenario: A shifted receipt
- **WHEN** a file tool's write adds lines above a cited range
- **THEN** the receipt's line numbers shift with the edit
- **AND** a citation below the edit still applies

#### Scenario: A write outside the file tools
- **WHEN** a shell command rewrites the file a receipt was minted from
- **THEN** a citation against that receipt no longer applies

### Requirement: A batched edit is all-or-nothing
A `file_edit` in ops mode and a `multi_edit` SHALL apply their operations in order with exactly one write. Any operation that fails SHALL abort the whole array and leave every file untouched, and the error SHALL name the operation that failed. Ops arrays SHALL accept line operations, anchor edits and read-receipt cites in one ordered array.

**Why:** An array is how a change spanning several spots is described, and a half-applied array leaves a file in a state nobody wrote — a deleted import with no replacement, half a signature change. All-or-nothing means a failed batch costs a retry, not a repair, and applying in order is what makes an earlier op's line effect visible to a later one.

**Decisions:**
- A failing op writes nothing at all; the array is one atomic write (src/tool/agent/edit_ops.rs).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src/tool/agent/edit_ops.rs and HOW 007deb37

#### Scenario: A failing op
- **WHEN** the third operation of an ops array cannot apply
- **THEN** none of the operations is written
- **AND** the error names the third operation

#### Scenario: Several files
- **WHEN** a `multi_edit` fails on one of its files
- **THEN** no file in the call is written

#### Scenario: An ordered array
- **WHEN** an op deletes lines above an anchor used by a later op
- **THEN** the later op applies to the content the earlier op left

### Requirement: A result too large to show is archived and named
A tool result too large to hold in context SHALL be archived in the project's memory database and replaced with a bounded preview that names the archive row's id. `expand_result` SHALL serve the archived original by that id, or by keyword search when the id is unknown, bounded per serve and paged by `start_line` and `max_lines`, and SHALL be read-only.

**Why:** Truncating a result loses the one line the model needed and gives it no way to ask for the rest; keeping it whole crowds out everything after it. Archiving keeps both: a small preview that says where the whole result is, and a tool that fetches the part wanted. Naming the id in the preview is what makes the archive reachable, because a model cannot guess a row id.

**Decisions:**
- Large results are archived and named rather than truncated, and `expand_result` pages the original (src/tool/agent/expand_result.rs; plan 6dd8e25f).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src/tool/agent/expand_result.rs; plan 6dd8e25f

#### Scenario: An oversized result
- **WHEN** a tool returns more than the context can hold
- **THEN** the model sees a bounded preview naming the archive id
- **AND** the whole result stays retrievable

#### Scenario: Fetching the rest
- **WHEN** `expand_result` is called with the archive id
- **THEN** it serves the original, paged by `start_line` and `max_lines`

### Requirement: A failed tool is reported as failed
Every tool-role message SHALL be constructed by the one constructor that sets the tool-result error flag, and the agent's tool loop SHALL set that flag from the tool's own success value. Every path that returns a result the tool never ran — an interrupt's orphan synthesis, a malformed-arguments retry, a hard stop — SHALL mark the result as an error. The flag SHALL reach the provider's wire format, and it SHALL serialize only when true so histories stored before it existed read as success.

**Why:** A tool result is what the model reads to decide its next move, so a failed call that looks successful teaches it to build on a file it never wrote. The constructor is the only place the role is set so that "what kind of message is this" and "did the tool fail" cannot drift apart, and marking not-run results as errors keeps silence from reading as success. Reporting a tool turn as done when no result arrived is the same mistake one layer up, which is why a stream without its final delta still reports tool calls.

**Decisions:**
- The only `role: Role::Tool` literal sits inside `Message::tool_result`, the flag defaults to false, and a stream whose `message_delta` never arrived reports `FinishReason::ToolCalls` unless an explicit stop reason says otherwise (SPEC record "tool-failure truth on the wire" — Message.tool_is_error invariant, plan 49f53bf5).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC record "tool-failure truth on the wire — Message.tool_is_error invariant + stop_reason inference" (plan 49f53bf5, commit 302612e)

#### Scenario: A tool that fails
- **WHEN** a tool returns a failure
- **THEN** its tool-role message carries the error flag
- **AND** the provider serializes it as a failed tool result

#### Scenario: A tool that never ran
- **WHEN** a turn is interrupted, its arguments are malformed, or a hard stop synthesizes results
- **THEN** the synthesized result is marked as an error

#### Scenario: A stream without its final delta
- **WHEN** the stream ends after a tool use without a `message_delta`
- **THEN** the turn reports tool calls rather than completion

### Requirement: A tool result routes to its call
A tool result SHALL be delivered to the transcript entry of the call that produced it, matched by the call's id, and a result whose id belongs to another call SHALL fall through to its own card. The transcript entry SHALL carry the owning call's id, its position and its arguments, and a card SHALL show them — a git read its operation and target, a memory search its query, record type, tier and limit — so the result is readable without the request beside it.

**Why:** A result attached to the wrong call is worse than no attachment: the card shows a query the tool never ran, and the real call stays spinning forever. Matching on the id is the only correlation the provider guarantees. Showing the arguments on the card is what makes an old transcript readable, since the request may be many turns above the result.

**Decisions:**
- A tool result finalizes a transcript entry only on `entry.id === tool_call_id`; a foreign result falls through to its own card (SPEC record 2026-08-25, plan 233773ab).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC record 2026-08-25 "id-correlated tool_result routing" and plan 233773ab

#### Scenario: Two tools in flight
- **WHEN** two tool calls are in flight and one result arrives
- **THEN** only the entry whose id matches is finalized
- **AND** the other card keeps its running state

#### Scenario: A readable card
- **WHEN** a git read or a memory search completes
- **THEN** its card shows the operation or query it ran

### Requirement: The git tool's write subcommands always ask
The `git` tool SHALL require approval for every call, and `merge` and `push` SHALL force the interactive prompt so that no safety mode and no stored rule can auto-run them. `restore` SHALL take only its structured fields, SHALL reject non-empty `args`, and SHALL pass the paths after `--`; read queries SHALL accept extra flags through a denylist for `status`, `diff` and `log` and an allowlist for `branch list`; `diff` output SHALL never be truncated, while every other subcommand SHALL obey the 100 KiB cap.

**Why:** Merge and push are the two commands that land or publish work, which is exactly the decision the project's rules reserve for a human or the lead's deliberate call; an approval that a stored rule can satisfy is no approval. Truncating a diff would hide the line a review is about, so diff is the one read that must arrive whole. Structured fields keep a restore from turning into an arbitrary git command.

**Decisions:**
- `never_auto_for` names merge and push so the prompt cannot be skipped, and restore is a structured subcommand whose extra args are refused (src/tool/agent/git.rs; plan bb2252bd).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · plan bb2252bd and SPEC record 2026-08-27 "git tool: structured restore"

#### Scenario: Merge in an autonomous session
- **WHEN** the lead calls the git tool's `merge` while a safety mode would auto-approve
- **THEN** the interactive approval prompt is still required
- **AND** the merge does not run without it

#### Scenario: Restore with extra args
- **WHEN** a `restore` call carries non-empty `args`
- **THEN** the call is refused

#### Scenario: A huge diff
- **WHEN** a `diff` query returns more than 100 KiB
- **THEN** the whole diff is returned

### Requirement: MCP trust is approval-only
A per-server `trusted` flag SHALL change an MCP adapter's safety to auto-run for approval only. A trusted server's tools SHALL skip the per-call prompt, and trust MUST NOT widen any other gate: the auto-run visibility filters SHALL exclude every `mcp__` name. A server SHALL be untrusted by default.

**Why:** An MCP server is somebody else's code, and the prompt is the one place a person sees what it is about to run. Trust exists because a server used constantly makes that prompt noise, but it can only be a statement about approval — letting it also widen plan-first or read-only behaviour would turn a convenience setting into an escape from the rules that govern every other tool. Defaulting to untrusted keeps the safe choice the one nobody had to make.

**Decisions:**
- DECISION 173f8cfa: per-server trust is approval-only; health is lazy idle expiry plus a status map, not a background probe.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · DECISION 173f8cfa and src/mcp/tool.rs

#### Scenario: A trusted server
- **WHEN** a server is trusted and one of its tools is called
- **THEN** no per-call approval prompt appears

#### Scenario: A trusted server and plan-first mode
- **WHEN** plan-first mode is active and a trusted server's tool is offered
- **THEN** trust does not make the tool visible or runnable

#### Scenario: A new server
- **WHEN** a server is configured without a trust setting
- **THEN** its tools require approval

### Requirement: MCP hooks and permissions are enforced where the server runs
The app-side Claude Code server SHALL run the hook modes (`notices`, `gate-agent`, `hint`) and the background `wait` command without starting Mnemo2 and without writing Claude Code's settings. Without a run file naming the caller's project a hook SHALL return before any network call, and every hook failure SHALL end in no output. The one-time permission offer SHALL be appended to a real tool result and SHALL leave a marker so it is made once per machine; a problem reading or writing those files SHALL skip the offer and never fail or delay the tool call.

**Why:** A hook that errors can break the user's session, and one that starts Mnemo2 can start it behind the user's back; no output and no spawn is the only safe failure. The permission offer is written where Claude can see it and acted on by the user's own edit, because a program that silently widens its own permissions is a program whose approval means nothing.

**Decisions:**
- DECISION 173f8cfa: hooks and permission enforcement live in the app-side server, not in the client.

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · DECISION 173f8cfa, src-tauri/mnemo2-app/src/mnemo2_mcp/hooks.rs and permissions.rs

#### Scenario: A hook with no project
- **WHEN** a hook runs and no run file names the caller's project
- **THEN** it returns without making a network call

#### Scenario: A hook failure
- **WHEN** a hook cannot reach the server
- **THEN** it emits no output and Mnemo2 is not started

#### Scenario: The permission offer
- **WHEN** Claude uses a Mnemo tool for the first time on a machine
- **THEN** one tool result carries the offer text
- **AND** the user's own edit of Claude's settings is what adds the allow rules

### Requirement: load_tools reveals a group on the next message
`load_tools` SHALL add the named group's tools to the request that follows the reveal, and SHALL return those tools' names and required parameters — full descriptions for a group of eight or fewer. The group table SHALL hold the static base groups plus one `mcp.<server>` group per enabled server, and revealing an MCP group SHALL connect, list that server's tools and materialize one adapter per remote tool.

**Why:** Sixteen browser or MCP schemas cost tokens on every request even in a turn that never uses them, and a model cannot call a tool whose arguments it has never seen. A two-step reveal keeps the schema out of the request until the turn that needs it. The reply's parameter list is what lets the model form the call correctly on the very next message instead of guessing.

**Decisions:**
- A group's tools join the request after the reveal, not in the same message, and an already-loaded group's retry is answered shortly (src/tool/agent/load_tools.rs).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · src/tool/agent/load_tools.rs

#### Scenario: A revealed group
- **WHEN** `load_tools` names a group
- **THEN** the reply lists the group's tools and their required parameters
- **AND** the next request carries those tools

#### Scenario: An MCP group
- **WHEN** the revealed group is `mcp.<server>`
- **THEN** the server is connected and its tools are listed
- **AND** each remote tool becomes one callable adapter

### Requirement: A result names the next hop
A `graph_search` result with matches SHALL carry a `next` field holding the exact follow-up graph call for the first hit — `graph_context` with its id, plus `graph_impact` for the blast radius — and a total miss SHALL carry no `next`. A tool called with a missing required field SHALL answer with the shared empty-call sentence built by the contract helper, naming the field and an example, and the argument-error path SHALL carry the recovery hint.

**Why:** A search result that names the symbol but leaves the caller to re-type the id invites a mis-copied id and a wasted call; carrying the exact next call turns the chain into one hop. The shared empty-call sentence exists because hand-copied blocks drift: seven tools that each describe "you must pass an id" in their own words drift apart, and the model cannot learn the rule if it is stated seven ways.

**Decisions:**
- Tools with required fields build their empty-call text from `tool_contract::contract`, and graph hits carry `next` while a miss does not (SPEC record "tool_contract helper + graph_search next chaining pointer", plan aff95a51).

**History:**
- 2026-12-03 · added · backfilled from plan af28001d "OpenSpec specs carry their reasoning and revision history, and cover the whole product" · SPEC record "tool_contract helper + graph_search `next` chaining" (plan aff95a51, commit 260d1f5)

#### Scenario: A matched search
- **WHEN** `graph_search` returns at least one hit
- **THEN** the result's `next` names the `graph_context(id=…)` call for the first hit

#### Scenario: A total miss
- **WHEN** `graph_search` matches nothing
- **THEN** the result carries no `next` and redirects to `search`

#### Scenario: An empty call
- **WHEN** a tool with a required field is called with no arguments
- **THEN** the error carries the shared empty-call sentence, the field and an example

### Requirement: Spec hygiene tools are available to the lead
The MCP server SHALL expose plan_spec_finding, plan_backfill_spec and spec_hygiene to the lead alongside the other plan tools, and team_merge SHALL accept spec_impact_reason.

**Why:** Drift findings, backfills and the hygiene report are only enforceable if the lead can act on them from Claude Code; a gate whose remedy tool is not reachable would just block plans.

**History:**
- 2026-12-04 · added · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · new plan tools and the team_merge argument · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)

#### Scenario: The tools are listed
- **WHEN** the lead lists Mnemo's tools
- **THEN** plan_spec_finding, plan_backfill_spec and spec_hygiene are present

### Requirement: The waiter can follow notices without exiting
`mnemo2-mcp wait --follow` SHALL print every notice as one line and keep running, draining a notice only when it is printed, and SHALL exit with a final stopped line when no Mnemo2 instance answers for five minutes or the lead is released.

**Why:** The plain waiter exits after the first notice, so the lead restarted it about 850 times in FactoryGame. A line-per-notice follower works with Claude Code's Monitor tool, which wakes the lead per line, removing the restart round trip. Rejected: pushing notices only through the PostToolUse hook (it fires only when the lead is already calling tools).

**History:**
- 2026-12-06 · added · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · Added wait --follow. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)

#### Scenario: Two notices
- **WHEN** two notices arrive while wait --follow runs
- **THEN** two lines are printed and the process keeps running

### Requirement: Back-to-back single edits to one file are nudged toward a batch
When a `file_edit` call in single mode succeeds on the same file as the previous successful single-mode `file_edit` of that tool instance, its result SHALL carry one advisory note recommending one `file_edit` call with `ops` for that file and one `multi_edit` across files. The note SHALL appear once per streak (on the second edit only), SHALL NOT change the edit or turn a success into an error, and an `ops`-mode edit or an edit to another file SHALL end the streak; a failed edit neither counts nor ends it.

**Why:** Measured on an ergo worker: 47 of 76 single file_edit calls came directly after an edit to the same file, each a full round trip re-sending about 100k tokens of context, while the tools already offer an ordered ops batch. A prompt rule alone did not change such habits in earlier steering work; advice at the moment of tool choice did. Blocking or auto-merging edits was rejected: an edit must always apply as sent.

**Decisions:**
- Advisory only, once per streak, to avoid noise
- State per tool instance (each worker has its own), never persisted
- Other tool calls between two edits do not break the streak, since edit, read, edit is the common shape

**History:**
- 2026-12-08 · added · plan 892de584 "Workers batch their edits and reads: prompt rule plus a same-file edit nudge" · added: a same-file single-edit streak note on file_edit's result · [change](../../changes/archive/2026-12-08-892de584-workers-batch-their-edits-and-reads-promp/)

#### Scenario: Second single edit to the same file
- **WHEN** a worker's file_edit in single mode succeeds on a.txt
- **WHEN** its next file_edit in single mode succeeds on a.txt
- **THEN** the second result carries the batching note
- **AND** the first result does not

#### Scenario: The note fires once per streak
- **WHEN** a third consecutive single-mode file_edit succeeds on a.txt
- **THEN** its result carries no batching note

#### Scenario: An ops edit or another file ends the streak
- **WHEN** single edit a.txt, then an ops-mode edit of a.txt, then a single edit of a.txt
- **THEN** no result carries the batching note

### Requirement: The pre-search hint points long lead commands at lead_run
The PreToolUse `hint --pre-search` hook SHALL add context suggesting lead_run when a Bash or PowerShell command in a registered Mnemo project starts with a known long build or test command, and MUST stay silent inside a `.worktrees` checkout, outside a registered project and for other commands. It MUST NOT block the command or set a permission decision.

**Why:** A lead that forgets lead_run runs its builds in a shell again and the user sees nothing. A nudge in the existing non-blocking hint reaches every project's lead without a new hook; blocking was rejected because the shell command is still valid and lead_run only takes allow-listed commands.

**History:**
- 2026-12-18 · added · plan 8a3f8b06 "Live output pane: lead_run tool, output tail in the summary, rebuild log, Claude Desktop pane" · Added the lead_run hint for long build and test commands. · [change](../../changes/archive/2026-12-18-8a3f8b06-live-output-pane-lead-run-tool-output-tai/)

#### Scenario: Long build in the lead checkout
- **WHEN** the lead runs cargo test --workspace through Bash in a registered project
- **THEN** the hook adds context naming lead_run
- **AND** the command still runs

#### Scenario: Worker checkout stays quiet
- **WHEN** the same command runs inside a .worktrees checkout
- **THEN** the hook adds nothing

### Requirement: plan_step_done records a closing verification
The plan_step_done tool SHALL take an optional closing_verification of at least 40 characters after trimming, and its step SHALL be optional when closing_verification is given. It SHALL record the verification with the plan's current landed merges before it ticks a step, append it to the plan's Progress, say in its result that it was recorded, and then try the close as before. A shorter text SHALL be refused without ticking anything, and a call with neither step nor closing_verification SHALL be refused.

**Why:** The closing verification needs a call that the external lead already makes at the end of a plan and that tries the close, so recording it never costs a second call to retry the close. plan_step_done is that call; a plan_update field or a separate tool was rejected because neither tries the close. Making step optional covers a plan whose steps were all done by workers, where the lead has no step of its own to tick.

**History:**
- 2026-12-29 · added · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · plan_step_done takes closing_verification, with step optional · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)

#### Scenario: Recording without a step
- **WHEN** the lead calls plan_step_done with plan_id and a 60-character closing_verification
- **THEN** the result says the closing verification was recorded
- **AND** the close is tried

#### Scenario: A short verification is refused
- **WHEN** plan_step_done carries a step and a closing_verification shorter than 40 characters
- **THEN** the call is refused
- **AND** the step stays undone

### Requirement: The waiter recovers only changes that really happened
While it waits, `mnemo2-mcp wait` SHALL re-read the workers every five minutes and print, once, a change the lead must act on that no notice announced: a worker that completed, failed or was interrupted, a check run Mnemo finished and recorded, or a finished regression proof. It SHALL take a finished check run only from Mnemo2's own record of that run, with the run's tip and its passed and failed counts. Checks recorded by the lead or by the worker MUST NOT be reported as a finished run or marked as announced.

**Why:** A lost notice leaves the lead waiting forever, so the waiter needs a safety net; but a false one tells the lead to merge while the real run is still going, and marks it as announced, so a real loss would then stay silent. Recorded results cannot tell who ran them, so comparing them was wrong. Rejected: staying silent only while a run is in progress (a check recorded by hand without any run would still be announced), and a source field in the saved worker record (a format change for something only the last run needs).

**Decisions:**
- Mnemo2 keeps the last finished and recorded check run per worker in memory and reports it as `check_run` in the `/lead/reconcile` reply.
- A reply without `check_run` recovers no checks line.

**History:**
- 2026-12-31 · added · plan 7b78e52b "The waiter announces only check runs Mnemo finished" · The five-minute check announces a finished check run only from Mnemo's own record of it · [change](../../changes/archive/2026-12-31-7b78e52b-the-waiter-announces-only-check-runs-mnem/)

#### Scenario: The lead records checks by hand
- **WHEN** the lead records passed checks on an idle worker, whether or not Mnemo's own run is in progress
- **THEN** the waiter prints no checks line and marks nothing as announced

#### Scenario: A finished run's notice was lost
- **WHEN** Mnemo finished and recorded a check run on a completed or reviewed worker and no notice announced it
- **THEN** the next five-minute check prints that run's tip and its passed and failed counts once
- **AND** it names team_merge when nothing failed and team_route_fix otherwise

### Requirement: Every Mnemo tool offered to Claude Code says what it is and whether it changes something
Every tool that Mnemo offers to Claude Code SHALL carry a title and readOnlyHint, and destructiveHint when it is not read-only. A tool SHALL be marked read-only only when a call changes no project file, branch, worker, plan, host or record, and destructive when a call ends, removes, undoes or retires something. A tool without an entry in the table of titles MUST be reported as changing and destructive.

**Why:** Claude Code shows the title to the user and uses the hints to decide what may run side by side or without asking. Until now only the two tools that need approval had hints and none had a title, so a pure lookup looked as risky as a merge. Rejected: deriving the hint from the approval level alone, because many tools that run without approval still change a plan or a worker.

**Decisions:**
- Counting a use is no change: becoming the lead, the recall gate, a record's strength.
- team_hosts keeps one tool for listing and changing hosts and is marked destructive as a whole.

**History:**
- 2027-01-01 · added · plan 7a5a3c09 "Shorter plan answers and lead guide, tool titles, and a privacy page" · Every tool has a title and hints from one table. · [change](../../changes/archive/2027-01-01-7a5a3c09-shorter-plan-answers-and-lead-guide-tool/)

#### Scenario: Listing tools
- **WHEN** Claude Code lists Mnemo's tools
- **THEN** each has a title and readOnlyHint
- **AND** team_status is read-only and team_delete is destructive

#### Scenario: A forgotten tool
- **WHEN** a new tool is offered without an entry in the table
- **THEN** it is reported as not read-only and destructive

## History

- 2026-12-04 · plan 95b64c9b "OpenSpec hygiene enforced by Mnemo: committed closes, ownership lint, spec History, revisions, drift pass, backfill" · added "Spec hygiene tools are available to the lead" — new plan tools and the team_merge argument · [change](../../changes/archive/2026-12-04-95b64c9b-openspec-hygiene-enforced-by-mnemo-commit/)
- 2026-12-06 · plan 55ffe93e "Lead round trips: follow waiter, queued merges, self-registering agents, auto bookkeeping, team_integrate at the moment of need, short replies" · added "The waiter can follow notices without exiting" — Added wait --follow. · [change](../../changes/archive/2026-12-06-55ffe93e-lead-round-trips-follow-waiter-queued-mer/)
- 2026-12-08 · plan 892de584 "Workers batch their edits and reads: prompt rule plus a same-file edit nudge" · added "Back-to-back single edits to one file are nudged toward a batch" — added: a same-file single-edit streak note on file_edit's result · [change](../../changes/archive/2026-12-08-892de584-workers-batch-their-edits-and-reads-promp/)
- 2026-12-18 · plan 8a3f8b06 "Live output pane: lead_run tool, output tail in the summary, rebuild log, Claude Desktop pane" · added "The pre-search hint points long lead commands at lead_run" — Added the lead_run hint for long build and test commands. · [change](../../changes/archive/2026-12-18-8a3f8b06-live-output-pane-lead-run-tool-output-tai/)
- 2026-12-29 · plan 46d0c91a "A plan closes only after a passing lead check and the lead's recorded closing verification" · added "plan_step_done records a closing verification" — plan_step_done takes closing_verification, with step optional · [change](../../changes/archive/2026-12-29-46d0c91a-a-plan-closes-only-after-a-passing-lead-c/)
- 2026-12-31 · plan 7b78e52b "The waiter announces only check runs Mnemo finished" · added "The waiter recovers only changes that really happened" — The five-minute check announces a finished check run only from Mnemo's own record of it · [change](../../changes/archive/2026-12-31-7b78e52b-the-waiter-announces-only-check-runs-mnem/)
- 2027-01-01 · plan 7a5a3c09 "Shorter plan answers and lead guide, tool titles, and a privacy page" · added "Every Mnemo tool offered to Claude Code says what it is and whether it changes something" — Every tool has a title and hints from one table. · [change](../../changes/archive/2027-01-01-7a5a3c09-shorter-plan-answers-and-lead-guide-tool/)
