# Mnemo2 — real lead, review, and team integration

A standalone Svelte 5 workspace for the Mnemo2 **lead + team** cockpit. In the
native Tauri host the lead conversation and worker team are real: one shared
headless-engine `Engine` backs every session, each worker gets its own
`wt/agent-*` branch and linked git worktree, and messages route both ways. The
browser-only Vite session has no engine behind it, so it shows an explicit
native-shell-required state instead of simulating anything.

The lead owns a workflow for each task, tasks are independent, and lead and
worker models are visible wherever an agent appears. Reviews and findings are
durable, checks bind to the exact worker commit, merges are serialized and
local, and worker cost is telemetry, not a budget. No review or merge result is
simulated.

## Run

From the repository root:

```bash
npm install
npm run dev:mnemo2       # http://127.0.0.1:5180 — browser-only preview (needs the native shell)
npm run check:mnemo2     # svelte-check (0 errors / 0 warnings expected)
npm run test:mnemo2      # Vitest interaction, adapter, reducer, and policy tests
npm run build:mnemo2     # -> target/mnemo2-dist
```

Native lead host (run Vite in a first terminal):

```bash
npm run dev:mnemo2         # terminal 1: Vite on 5180
npm run dev:mnemo2:native  # terminal 2: Tauri host + real lead
npm run build:mnemo2:native
```

`mnemo2` is a separate npm workspace (`mnemo2/`). Vite uses port **5180** and
outputs to `target/mnemo2-dist`. The native host uses its own
`src-tauri/mnemo2-app/tauri.conf.json` and binary; it registers only Mnemo2's
own commands. It also clears inherited
`WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`, so it never picks up a CDP debugging
port (9222) from a parent process.

The native host is the `mnemo2` Cargo feature; `npm run test:mnemo2:native`
runs the feature-enabled Mnemo2 lib tests.

## Preview scenes (dev only)

`preview.html` renders the real app shell against sample data, so a UI change
can be reviewed in a browser without the native host:

```bash
cd mnemo2
npx vite                   # http://127.0.0.1:5180/preview.html
```

Pick a screen with `?scene=<name>`; a missing parameter renders
`mission-control`, an unknown one shows an index of the links:

- `mission-control` — the team list with a worker selected whose thread has
  Markdown headings, inline and fenced code, a list, and tool rows in the
  done/running/failed states.
- `worker-thread` — the same thread beside the lead chat, for a needs-you
  worker.
- `lead-chat` — the lead conversation: plan, dispatch, review, merge, tool row.
- `lead-idle` — the top bar with an idle Claude Code lead badge.
- `delete-sheet` — the delete-old sheet with one superseded worker.
- `panel-team-diff`, `panel-team-graph`, `panel-cost-trace`,
  `panel-plans-memory` — the side panel open beside Mission Control, the Cost
  tab and the Plans tab.
- `mission-control-dark`, `lead-chat-dark`, `graph-dark` — the mission-control,
  lead-chat and Graph scenes in the dark palette (`[ui] theme = "dark"`).

Add `&theme=light` or `&theme=dark` to any scene to review it in that palette
instead — for example `preview.html?scene=settings-appearance&theme=light`. A
preview repaint never overwrites the saved theme.

The sample data lives in `src/test/previewScenes.ts` (test-side code built on
`src/test/fixtures.ts`). Nothing of it reaches the production bundle:
`preview.html` is not a Vite build input and no production file imports the
preview module, so `npm run check:no-mock` still passes and `vite build` writes
only the app.

## Native lead

- **Runtime.** `LeadRuntime` starts the existing `mnemo::headless::Engine`,
  registers `WorkflowPolicyFactory` as `mnemo.workflow`, and opens one lead
  `AgentSession` under `ApproveViaApi` / `ApproveEachAction`.
- **Events.** Every session event is forwarded on one Tauri channel,
  `mnemo2://lead-event`, as
  `{ generation, event: { agent, event: { kind, … } } }`. A model switch resumes
  a fresh session and advances `generation`; the frontend ignores stale
  generations.
- **Commands.** `lead_open`, `lead_snapshot`, `lead_prompt`, `lead_interrupt`,
  `lead_set_model`, `lead_approve`, `lead_answer`, `lead_close`.
  `lead_prompt` takes `{ text, images }` — base64 data-URL attachments ride
  the turn like a headless prompt's images, the `images` key may be omitted
  by legacy callers, and a busy lead receives the submission as a queued
  steer (`SessionCommand::Steer`, same payload) injected at the next safe
  turn boundary instead of an error.
- **State.** All of a project's Mnemo2 state lives inside the project, in
  `.coding/mnemo2/`, so deleting the project deletes its history.
  `lead.json` holds the model spec, reasoning effort, project identity,
  transcript, and save time; `team.json` holds the worker ledger and
  live-session cap; `preferences.json` holds workbench preferences.
  `workspace/` contains the per-session plan directory. The folder carries its
  own `.gitignore` (`*`): its contents are per-machine (absolute worktree
  paths, multi-MB transcripts), and a lead save must never dirty the checkout
  that merges and cleanup require clean. Because a repository or archive can
  ship its own `.coding/mnemo2/`, the folder is trusted only when stamped
  (`owner`) with this machine's random id (`state-owner-id`, kept in the
  Mnemo config dir — `~/.mnemo`, or `$MNEMO_HOME` — so Mnemo2 started by the
  Claude plugin and started by hand agree): an unstamped or foreign-stamped
  folder that holds state is refused, never resumed, and the start screen
  says why. A previous app-data copy of the id is migrated once, first
  launch wins; a folder stamped with the other id is refused once, recovered
  by renaming `.coding/mnemo2` aside. A different `MNEMO_HOME` between
  launches gives a different id. The
  `.coding` and `mnemo2` folders must be real folders (no links/junctions)
  resolving inside the project, and the `.gitignore` is rewritten on every
  open. Earlier builds kept this state in the app-data directory
  (`com.mnemo.mnemo2/projects/<sha256>/`); it is no longer read. Endpoints and models come from the normal Mnemo config directory
  (`$MNEMO_HOME` or `~/.mnemo`).
- **Models.** The picker lists every configured `endpoints.toml` model as
  `endpoint / model` (the configured default is marked), so equal model ids on
  different endpoints never look alike. Beside it, a reasoning-effort picker
  offers that model's allowed efforts (`reasoning_efforts`, or the standard
  list plus `off`) and a "default" entry showing its configured effort; it is
  hidden for endpoints without `supports_reasoning_effort`. The lead's model
  and effort persist in `lead.json`; a change is allowed only while idle and
  resumes the saved transcript (`lead_set_model { spec, reasoningEffort }`).
  Mission Control's dispatch bar uses the same picker, and `team_dispatch`
  takes an explicit `reasoning_effort` validated against the chosen model and
  kept on the worker record for every later session.
- **Interaction.** The composer sends through the real session. While a turn
  runs, the send button becomes a stop button; `lead_interrupt` cancels the
  generation without closing the session. Errors render inline with **Retry**;
  pending approvals and questions render inline with their actions. The lead
  snapshot carries the question text, options, and approval tool name (the
  engine snapshot keeps only the id), and while a question is open the
  composer sends a free-form answer.
- **Restore.** The transcript is persisted when a turn finishes or parks and is
  resumed on the next native open.
- **Projects.** `project_list` / `project_add` / `project_pick_folder` read and
  write the shared `projects.toml` registry. A picked folder is canonicalized,
  must be a directory, and gets a folder-derived name (duplicate basenames get a
  numeric suffix). No seeded project paths remain.

## Native team

- **One engine.** `TeamRuntime` spawns workers on the *same* `Arc<Engine>` as the
  lead — never a second engine.
- **Worktrees.** Each new worker or audit gets `wt/agent-<id8>` at a reusable
  `<project>/.worktrees/pool-<n>` checkout, forked from the lead's current
  branch tip (not `main`). The branch name is unique per worker; provisioning
  fails loudly on a collision. `.worktrees/agent-<id8>` folders belong only to
  workers dispatched before pool checkouts were introduced. Cross-instance
  reuse is coordinated with `.worktrees/pool-<n>.claim`: a fresh claim skips
  that pool, while a claim older than ten minutes is stale only when its
  recorded owner process is no longer alive and may then be reclaimed. A pool
  that no worker record holds but that still sits on a `wt/agent-*` branch (a
  lost or zeroed ledger, a crash between a merge and the release) is given back
  before the next dispatch and when idle pools are trimmed: Mnemo detaches it —
  the branch and its commits are kept — once it has had no Git activity for an
  hour and carries no uncommitted work, so it is reused warm or trimmed. One
  with uncommitted work is left exactly as it is and named to the lead once.
- **Executor surface.** Workers use a dedicated Mnemo2 executor prompt, not the
  original Mnemo workflow's read-only reviewer profile. They run with
  `ToolSelection::all()` minus `create_plan`, `update_plan`, `finish`,
  `spawn_agent`, and `ask_user`; planning and review stay on the lead's main
  thread. Workers do the bulk of the implementation: the lead's team rules tell
  it to delegate every self-contained task, never to brief a worker as
  read-only or content-only, and to pick each worker's model per task. Worker
  sessions run without any session limit (no request, token, cost, or
  wall-clock cap); the lead or user stops a worker explicitly. **Audit
  workers** (independent reviewers for high-risk work) are read-only: no file
  mutation, no commits, no merge, no spawning, no user questions, and no plan
  steps.
- **Events.** Worker events are forwarded on `mnemo2://team-event` as
  `{ worker_id, generation, event }`. The frontend ignores stale generations.
  The engine bus is shared by the lead and every worker, so each pump keeps
  only its own session's events (`SessionEvent::is_from`); a worker's
  auto-answered `message_parent` call never counts as needing the user.
- **Worker thread.** A worker's Thread renders like the lead conversation:
  the brief and lead replies, the worker's Markdown, its `message_parent`
  reports as messages, every tool call as an activity card, and `[harness …]`
  notes labeled as such (system prompts are hidden). Streamed text, tool calls,
  output, and results appear live from the event stream; when the turn's
  transcript is saved, the saved conversation replaces the live tail. Stream
  deltas never refetch the team ledger. The engine keeps the per-request
  workflow tail and context footer out of every export and strips any an older
  build leaked into a saved transcript on resume.
- **Commands.** `team_snapshot`, `team_dispatch`, `team_message`, `team_pause`,
  `team_interrupt`, `team_stop`, `team_resume`, `team_compact`, `team_review`,
  `team_record_check`, `team_resolve_finding`, `team_review_fix`,
  `team_route_fix`, `team_merge`, `team_revert_merge`, `team_stop_all`,
  `team_set_slots`, `team_set_finished_kept`, `team_delete_preview`,
  `team_delete`, and `team_messages`.
- **Host tools.** The lead gets `team_dispatch`, `team_message`, `team_status`,
  `team_stop`, `team_resume`, `team_compact`, `team_review`, `team_check`,
  `team_resolve_finding`, `review_fix`, `team_route_fix`, `team_audit_dispatch`,
  `team_merge`, `team_revert_merge`, and `team_quality`. `team_quality` reports,
  per final tier and per model, how often merged work was first-pass, how many
  fix rounds and findings it took, how often it was reverted and how often a
  bug-fix plan merged the same files soon after — the evidence for tier and
  model choices. It also reports the window's edit-tool attempts and their
  failures by cause (misshapen arguments, receipt drift, emission artifact,
  out-of-range cite, `old_string` mismatch, stale-read interception, other), per
  model and worker and for the files that failed most, read back from the worker
  transcripts. Dispatch accepts a
  caller-stable worker
  ID, an optional `review_risk` (`standard`/`high`), and returns a
  model-facing JSON receipt with its real ID/status. Its `model` parameter is
  an enum of the exact configured `endpoint/model` specs. Retrying that ID with the
  same brief/model cannot duplicate the worker. Unknown explicit models are
  rejected before provisioning. TeamManager state is authoritative; the lead
  must not infer lifecycle from Git/files or edit `team.json`. Generic
  `spawn_agent` is removed from the advertised lead registry and denied as a
  fallback. Workers get `message_parent`, whose messages land in the lead
  conversation and are forwarded as attributed lead notices.
- **State.** `team.json` in `.coding/mnemo2/` is the worker ledger and stores
  the live-worker cap across restarts. Only TeamManager mutates it.
- **Worker checkouts.** New workers and audits use reusable
  `.worktrees/pool-<n>` checkouts. Merge and delete release them with a
  detached HEAD, keeping `target/`, `node_modules/` and the code graph warm for
  the next worker, and delete the worker branch. Legacy `.worktrees/agent-<id>`
  folders from before pooling are still removed during cleanup.
- **Deleting workers.** **Delete** in a worker's detail, or **Delete old** in
  Mission Control (merged, cancelled, stopped, interrupted, and failed workers),
  first shows a `team_delete_preview` of what goes: the record, transcript,
  telemetry, review, inbox messages, checkout, and `wt/agent-*` branch. A live
  session is stopped first; a merge in progress blocks deletion. Unmerged
  commits and uncommitted changes are discarded only when the confirmation
  says so (`team_delete` with `discard_work`). When some of the selected
  workers hold work the lead branch lacks, the sheet also offers to delete the
  others and keep those workers. Deletion releases a pool checkout
  instead of removing its folder. A branch that another worker record still
  uses (legacy ids sharing an 8-character prefix) is kept until its last record
  is deleted. The lead has no delete tool.
- **Instances overview.** Mission Control lists every Mnemo2 window running on
  this machine, this one included (marked "this window"): its open project, its
  running and waiting workers, today's cost (the Cost tab's per-day figure) and
  its version, refreshed every 10 seconds while the page is open. The rows come
  from the run files under `~/.mnemo/run` (stale ones are pruned) plus each
  instance's authenticated `POST /instance/summary`, asked in parallel with a
  1.5-second timeout; a window that does not answer keeps its row and shows
  "not answering". Clicking another window asks it to come forward through its
  `POST /instance/show`. The bearer tokens never leave the app process.

## Native workbench and project lifecycle

- **Diff** reads the selected worker's real Git delta, including working-tree
  and untracked changes. Merged workers use the recorded merge parent and
  reviewed tip; cleaned branches remain reviewable. Binary, sensitive, and
  truncated content is explicitly labelled. Worker-to-Diff navigation uses the
  same selected worker, never a hardcoded branch.
- **Plan** shows the active lead plan's real title, goal, and checklist from the
  current session's plans directory. It does not read a global plan stack or
  invent worker assignments.
- **Browser** is a native WebView2 child on Windows, with address navigation,
  real back/forward/reload, URL/title synchronization, and modal/resize
  visibility handling. Because the pane is an OS window above the whole UI,
  the store only lets it show on the open Browser tab of the Lead view with no
  team drawer or screenshot over it, and every visibility request carries a
  sequence number (`browser_set_visible { visible, seq }`) so a late, older
  "show" can never override a newer "hide". There is no iframe or CDP browser
  path. Other platforms
  offer an external-open fallback. Worker screenshot chips open actual sandbox
  PNG previews: a merged or otherwise released worker's screenshots are archived
  in `.coding/mnemo2/screenshots/<worker>/` before their checkout goes, so the
  chip keeps opening after the pool checkout is reused and after a restart.
  Chat links open the Browser pane.
- **Persistence** keeps each project's state in its own `.coding/mnemo2/` (see
  **State** under Native lead). Transcripts carry project identity and
  timestamps; worker slots, the finished-session cap and workbench preferences
  survive restart with backup recovery.
- **Lifecycle** includes real Git/session metadata, New project, Resume,
  Review, and Clean. Opening a second live instance on one project requires
  confirmation. Closing active work asks before stopping it. Cleanup removes
  only explicitly confirmed inactive clean worktrees; branches and dirty or
  conflicting work remain available for review. Cleaned workers are review-only.
- **Notifications** use the official Tauri notification plugin for real worker
  completion, review/input requests, failures, and conflicts when unfocused.
  Blocked-worker messages and failures also send deduplicated TeamManager
  notices to the actual lead session; they render as team activity, not human
  input. Duplicate transitions are suppressed, and nothing comes from fixtures.
- **Accessibility** includes modal focus management, keyboard resizing,
  readable small text, narrow-layout spacing, and a full-height workbench
  overlay with a back button.

## Tour

1. Pick a registered project, or **Open folder** to register a real one.
2. Send a message to the lead. Responses stream into the conversation and render
   sanitized CommonMark/GFM with task lists, tables, and highlighted code.
3. Choose the lead model from the composer or **Project settings**. The picker
   is disabled while a turn is running.
4. If the lead asks for approval or asks a question, resolve it inline. Use the
   stop button to cancel a running generation.
5. Open **Team** and dispatch a task (or let the lead call `team_dispatch`). Each
   worker gets its real branch, worktree, model, and workflow state; tasks
   advance independently. The lead uses a stable worker ID so an uncertain
   dispatch can be retried without duplication. Filter **Needs you / Active /
   Done**; the header shows live sessions against the configured slots.
6. Open a worker. **Thread** sends a real message (a steer while busy).
   **Review** shows exact-tip checks, findings, risk, structured review evidence,
   audit linkage, and merge records. Apply a one-file `review_fix` with exact
   text, route larger findings back to the worker, and close findings with
   evidence or a written `wontfix`. Before trusting the worker's summary, use
   **Diff** for your own unanchored pass. **Compact** compacts an idle worker or
   resumes a stopped/interrupted worker before compacting; the actual completion
   or error arrives from the session.
7. For a high-risk worker, `team_audit_dispatch` a fresh read-only audit at the
   current tip, then record the audit link and your adjudication in
   `team_review`. Once every finding is closed, the evidence is complete, any
   required audit matches the tip, and checks pass, merge into the local
   non-`main` lead branch. **Revert** is available before landing. **Stop all**
   closes live worker sessions while retaining their work. Token and cost
   figures are telemetry; there is no agent token or cost budget.
8. Open the side panel from the top bar on any main tab, then switch between
   **Browser / Diff / Plan / Files / Git / Trace / Graph / Memory / Quality**; the
   panel is resizable on desktop and full-screen on narrow layouts. The Quality
   tab shows how merged work held up per tier and per model over a 7, 30 or 90
   day window: merges, first-pass share, fix rounds, findings, reverts, later
   bug-fix merges touching the same files, cost per merge and the most
   recurring review finding categories.

## Review and merge policy

A worker merges only after the lead's review of its exact commit: structured
evidence from an unanchored diff pass, every check recorded on that commit and
passed, every finding fixed or closed with a written reason, and, for
`review_risk: "high"` work, an independent read-only audit at the same commit
with the lead's adjudication. `src/lib/review.ts` mirrors the native
merge-eligibility gate. The full policy is in
[docs/REVIEW-POLICY.md](../docs/REVIEW-POLICY.md).

## Claude Code as the lead

Claude Code (the CLI or the Claude Desktop Code tab, on the user's own Claude
subscription) can lead a Mnemo2 project in place of the built-in lead. It
plans, dispatches, reviews and merges through the same team tools. Workers
still run on the configured endpoints and tiers. Mission control shows it
all live. Setup and day-to-day use are in
[`mnemo2/plugin/README.md`](plugin/README.md).

- **Plugin.** `mnemo2/plugin/` is the "mnemo" Claude Code plugin (an MCP
  server, hooks and the `mnemo-lead`/`mnemo-plan`/`mnemo-review`/`mnemo-status`
  skills). The repository root's `.claude-plugin/marketplace.json` is the
  marketplace installed from GitHub (its `mnemo` entry prints the installed
  app's plugin folder); `mnemo2/.claude-plugin/marketplace.json` is the
  developer marketplace for a source checkout.
- **Helper.** `mnemo2-mcp` is a console binary built next to `mnemo2`.
  `npm run build:mnemo2:native` copies it into `mnemo2/plugin/bin/` and
  `~/.mnemo/bin/`.
  - `serve` bridges MCP stdio to the Mnemo2 instance whose open project
    contains the working directory. If there is none, it starts
    `mnemo2 --hidden --project <root>`, which runs in the tray with no window.
  - Outside a registered project it is inert.
  - `notices`, `wait` and `gate-agent` answer the plugin hooks.
- **Instances.** Each Mnemo2 instance writes `~/.mnemo/run/mnemo2-<pid>.json`
  (port, token, open project). The local API listens on 127.0.0.1 and
  requires the token. Several instances, one per project, keep working
  side by side.
- **External lead.** The first MCP call for a project attaches Claude Code as
  that project's external lead. Mission control then shows
  "Lead: Claude Code (external)".
  - TeamManager notices go to Claude Code instead of the built-in lead: they
    are appended to tool results, delivered by the PostToolUse hook, or wake
    an idle session through a background `mnemo2-mcp wait`.
  - The lead pane replaces the built-in chat with a "Claude Code is leading
    this project" panel that follows the team live; "Open the built-in lead
    anyway" reveals the chat behind a slim bar. Detaching brings the plain
    chat back.
  - Sending to the built-in lead asks for confirmation.
  - The lead detaches when the Claude session ends. After 10 minutes without
    a call or a waiter it is only released for silence: worker notices wait for
    its next call, waiter or hook and arrive in order. If it does not come back
    within 30 minutes (`agent_hand_back_minutes`), the release becomes a detach
    and the built-in lead takes over. A running waiter also re-checks the
    workers every 5 minutes itself, with no model, and reports a change no
    notice announced.
- **Claude Code's own agents.** While a project is attached, a PreToolUse hook
  makes Claude Code ask the user before `Agent`/`Task`/`Workflow` runs, so
  delegated work goes to Mnemo workers. `Explore` and `claude-code-guide`
  pass without a prompt; the list is `[claude_lead] agents_without_prompt`
  in `~/.mnemo/config.toml`.
- **Billing.** Only the lead uses the Claude subscription, inside Claude Code
  itself. Workers bill to their own endpoints. A Claude model as a worker
  needs an API key, like any other endpoint.

## What is real

- **Real (native lead):** streaming, model identity and picker, cancellation,
  transcript persistence/restore, and approvals/questions.
- **Real (native team):** worker sessions on the same engine, per-worker branch,
  worktree, brief, model, status, transcript, checks, findings, review/merge
  records, and pending interaction. Every control drives the native runtime;
  generic spawning is unavailable so no untracked worker can exist.
- **Real review and integration:** findings close only with fixed evidence or a
  written `wontfix`; the lead's unanchored diff pass and structured evidence,
  risk, and audit linkage bind to the exact worker tip. High-risk work requires a
  fresh read-only audit at that tip plus a lead adjudication. `review_fix` edits
  one existing non-test source file through a canonical, symlink-free path,
  commits only that scoped change, and invalidates old evidence. Larger fixes
  return to the tracked worker. Merge is
  serialized into the local non-`main` lead branch, aborts verified conflict-only
  merges without auto-resolution, never pushes, and supports guarded revert
  before landing. Successful merge closes the worker session and releases a
  verified clean checkout: a reusable pool stays detached with its build caches,
  while a legacy `agent-<id>` folder is removed (a worktree with new dirty work
  is retained). Merge deletes the worker branch with a safe `git branch -d` (a
  branch that is not fully merged is kept). The merge commit keeps the worker
  tip as its second parent for audit. Checkout release or removal is retried at
  every later merge and at every Mnemo2 start; the worker's note clears when the
  checkout is released or gone, and its branch is deleted then.
- **Real limits and telemetry:** live-session slots (`DEFAULT_SLOTS = 3`).
  There is no per-lead-turn delegation cap (removed by user decision 2026-10-31)
  and no cumulative worker token or cost budget. Worker sessions have no
  request, token, cost, turn, or wall-clock limit.
  Requests, prompt/completion/cached tokens, turns, and elapsed time come from
  real events and never trigger a budget pause. Cost is shown only when model
  pricing is configured; unknown cost remains unknown, and usage is always shown.
- **Real lead context indicator:** the top bar shows how much of the lead's
  context window is used as a small circular progress ring (green, amber, or
  red by fill level; neutral while the window size is unknown). Live
  `context_usage` events update it without a snapshot reload. Hovering, focusing,
  or clicking the ring opens a popup with the used/max totals, the
  per-role breakdown (system / user / assistant / tool) as proportional bars, and
  a **Compact now** button that sends a real between-turns compact command; the
  outcome arrives as `compact_started` / `compacted` lead events, and a busy or
  compacting lead disables the button.
- **Real recovery:** running workers reopen as interrupted, and `team.json` has
  a backup-recoverable replacement path. Conflict-only recovery can abort and
  verify clean; unrelated lead changes prevent automatic abort and remain in
  place for inspection. A completed merge is recovered only when its second
  parent proves the reviewed worker tip. Dispatch rollback deletes only a clean,
  newly provisioned branch whose tip still equals the dispatch base.
- **Native workbench and lifecycle:** actual lead plans, worker Git deltas,
  a native WebView2 Browser with real navigation/title events, sandboxed image
  previews, per-project state and preferences, guarded cleanup, instance
  warnings, close confirmation, and real worker notifications. No stand-in
  browser, plan, project, worker, or merge-success path remains.

## Layout notes

- Warm-white tokens, Inter UI, Source Serif 4 prose; prefers-reduced-motion is
  respected.
- Conversation-first: the lead chat and worker **Thread** are primary; review,
  checks, timeline, and merge are secondary disclosures. Human messages stay
  left-aligned and inline in exchange order. Prose is capped at 100 characters;
  code and tool details use the available width. Tool calls show compact human
  summaries with expandable real details and dotted consecutive-run connectors.
  Tool rows show real elapsed durations. Thinking with a live turn timer appears
  inline until the next tool call, and Stop stays available while busy or awaiting
  input. LLM errors and automatic retries stay visible at the conversation tail;
  terminal failures offer Retry and successful progress clears retry warnings.
- No project-wide run pipeline or phase diagram. Each task derives its own
  workflow from status, checks, findings, and merge state.
- Worker surfaces show a model badge; native lead surfaces keep the real
  configured model picker in the composer/settings without a redundant lead
  heading or lead-mark icons.
- Workbench lives beside the lead chat only; opening Mission Control hides it,
  mirroring the native-webview overlay rule. On narrow layouts it becomes a
  full-height overlay, with bottom navigation space reserved.
- The lead's "Waiting on …" and "Needs you: …" lines name live workers as
  inline buttons that open a worker output panel beside the chat: the same
  live Thread Mission Control shows (streamed messages, tool calls, screenshot
  links) plus a worker picker, model/status/plan header, a private steer box
  that sends `team_message`, and a Mission Control hand-off. A failed,
  conflict, stopped, or interrupted worker gets a banner with its error and
  Continue/Delete ways out. The panel shares the right side with the Workbench
  — opening one closes the other — and resets when the project changes or the
  worker vanishes from a sync.
- The team peek is anchored over the chat side.

## Design

The full design and its open decisions are in `.coding/design/mnemo2.md`.
