---
name: mnemo-plan
description: Plan a feature or bug fix on a Mnemo2 project's plan board before dispatching workers. Use only in a Mnemo2 project, when the Mnemo tools (plan_create, team_dispatch) are available, and the user asks for new work.
when_to_use: The user asks for a new feature, change or bug fix in a Mnemo2 project and no open board plan covers it yet.
---

# Plan first, then dispatch

In a Mnemo2 project all worker tasks belong to a step of a plan on the board. `team_dispatch` refuses a task without a `plan_id` and a 1-based `step`, and the plan is the record of intent every worker reads. Plan files live in `.coding/plans/<plan_id>.md`, with `board.json` beside them. They are written by the plan tools, so use the tools instead of editing the files by hand.

## 1. Scope

- Call `memory_search` with a query about the change and no `record_type` — mandatory before every `plan_create`, and enforced while you are the attached lead: `plan_create` is refused until a `memory_search` ran since your previous `plan_create` (or since you attached). Earlier decisions, known bugs and how-tos decide the design. For a defect, also `memory_search` with `record_type` "bug": a recorded root cause and regression test may already exist, and a `bug_fixing` `plan_create` is refused until one ran. A missed search no longer costs the plan: Mnemo runs it on the plan's title and goal, holds the plan as a draft and refuses with the results, so the retry is `plan_create` with the draft id alone.
- Call `plan_list` and `team_status`. If an open plan already covers the request, continue it with `plan_show` and `plan_update` instead of creating a second one.
- Read the code the change touches. Find the exact files, symbols, existing tests and the commands that verify them. Run `spec_owners` on those files before `plan_create`: it names the capabilities whose `governed_files` match them, the ones the spec deltas must cover.
- Ask the user only for what changes the plan: unclear scope, a choice between designs, or something expensive or risky. Otherwise state your assumptions in the plan.

## 2. Write the plan

Call `plan_create` with:

- `title` and `goal`: the outcome in one or two sentences.
- `kind`: `implementation` (the default), `research`, or `bug_fixing`. A defect is ALWAYS a `bug_fixing` plan, never `implementation`. It needs `bug` (the symptom), its context must name the regression test — which test, in which file, and how it fails without the fix — and the bare test function name is recorded with `plan_update` `regression_test` once it exists. Exception: a bug-triggered change that adds capabilities, new dependencies or spans multiple modules is an `implementation` plan, with the bug documented as motivation in `goal` and `context`. If you file a defect fix as `implementation` or `research`, the `plan_create` result appends a reminder line that bugs use `bug_fixing`: re-plan with the right kind unless the exception applies.
- `context`: at least 40 characters, in practice a page. Why the work exists, constraints, decisions already taken, exact file paths and symbols, and the verification commands. Workers read it, so write stable intent only. Never put status in it (commits, review state, what is next); that goes into `plan_update` `progress`.
- `steps`: ordered, each starting with a bold **header** and written as an implementation spec (see "Write each step as a spec" below), not a one-line task. The board refuses a step that names no file path (a research-only step may carry an explicit "no-code research" marker instead), so name the files each step touches.
- `interfaces`: contracts between steps (exports, signatures, data shapes, file ownership).
- `acceptance_scenarios`: observable outcomes, one per entry. Workers receive them, and high-risk dispatch requires at least one.

A refused `plan_create` is held as a draft: retry with its `draft_id` plus only the changed fields (`step_edits` `[{"step":N,"text":...}]` for single steps), never the whole plan.

The board also refuses a plan that is too thin to resume from.

### Sizing steps

- One step is one independently deliverable unit that one worker can finish, test and commit: a small module, one endpoint with its tests, one UI component.
- Give steps disjoint files. A file owned by two steps means either one step or a recorded interface.
- Order by dependency. A step that needs another's output is dispatched after that step merges. Only independent steps run in parallel.
- Add a final verification step for work only you can do, such as an end-to-end run. You tick it yourself with `plan_step_done`. An `implementation` or `bug_fixing` plan that merged a change other than Markdown files also closes only after a passing lead check and, while an external lead is attached, your closing verification recorded after the latest merge with `plan_step_done` (`plan_id` and `closing_verification`; `step` may be left out, so a plan whose steps were all ticked by workers still has a call to close it) — see "Keep the plan current" below.

### Write each step as a spec

Mnemo exists so that cheap models do the implementing. A cheap model follows instructions well but fills design gaps badly, so the plan makes the design decisions. It does not write the code. A step that names only the outcome ("add a loading state", "fix the cite bug") leaves the design to the worker and comes back for several review rounds. A step that spells out every line turns the worker into a typist and costs you as much as writing the code. Write the decisions:

- **Intent.** Why the step exists and what must be true when it is done.
- **Files and contracts.** Every file the step changes. Any new or changed contract with its exact shape: a public function's signature, a struct or wire type, an event name, an error message other code matches on. Name new things exactly, even before they exist.
- **Rules and edge cases.** What the code must do and must not do, as a list: empty input, zero, a resumed session, concurrency, a failure halfway, what must stay unchanged.
- **Traps.** What you know will go wrong: a lint the crate denies, a feature gate, a lock order, a file another plan is editing.
- **Tests.** Each test by name and what it must prove. For a bug, the regression test comes first and must fail on today's code.
- **Done checklist.** The commands to run and the observable result that means the step is finished.
- **Don't touch.** Files that other steps or parallel plans own.

Leave function bodies and test code to the worker. Spell out code only where the right choice is subtle and easy to get wrong. Detail that several steps share goes once into the plan `context`, and the steps refer to it.

You, the lead, write these specs yourself. Read the code they touch, so the names, signatures and line anchors are real. Put everything specific to the step in the step text, not only in the dispatch `brief`: the brief is not saved in the plan, so a worker that is resumed, compacted or switched to another model loses it.

First plan, then implement: write every step's spec before the first dispatch, not step by step as workers finish.

Only for really complicated work, where you cannot write the spec without substantial research (an unfamiliar subsystem, a performance question, several viable designs), may the first step be a spec-writing step on the `high` tier. It returns the specs, which you review and put into the plan, before any implementation step is dispatched.

### Acceptance and verification

- Put the verification commands (build, tests, lint) in the context and repeat the relevant ones in each brief.
- For each step, say what an observer can check afterwards: a test that passes, a command output, a screen state.
- For shared contracts, persistence, concurrency or security work you will dispatch with `review_risk` "high". That needs observable acceptance scenarios on the plan: `acceptance_scenarios` in `plan_create`, or `plan_update` `add_acceptance_scenarios` later. See the High-risk work section of the `mnemo-lead` skill.

### Spec changes and schemas

The project's current-state specs are OpenSpec files in `.coding/openspec/specs/<capability>/spec.md`: a purpose, then requirements with SHALL/MUST text and WHEN/THEN scenarios. `memory_search` finds their requirements, so search before planning a change to behaviour a spec already covers.

- `spec_deltas` on `plan_create` and `plan_update`: the requirements this plan changes, per `capability` — `added`, `modified`, `removed` (with a `reason`) and `renamed` (`from`/`to`). Added and modified requirements carry their SHALL/MUST `text` and one or more `scenarios` with `name`, `when`, `then` and optional `and`, plus **the reason the rule exists**: `why` (at least 40 characters: the problem it solves and the alternatives you rejected — the tool refuses an added or modified requirement without it), `decisions` (the decisions that shaped the rule, one per entry) and `change` (a one-line note that becomes the requirement's History entry). Renamed and removed deltas need no `why`. Run `spec_owners` on the plan's files first (see Scope): the deltas you write are the ones `plan_create` checks. Spec deltas are REQUIRED when the steps touch a capability's governed files: `plan_create` refuses without one, or without an explicit `spec_impact` `{none: true, reason}` for a plan that changes no specified behavior. A plan that touches no governed file is created freely, and the result adds a "Spec reminder" naming the spec. A plan that changes no specified behavior declares that with `spec_impact` `{none: true, reason}` — the same object on both tools, and on `plan_update` it exempts the steps that call adds. The delta scenarios count as the plan's acceptance scenarios, so they also satisfy the high-risk requirement above.
- `spec_edits` on the same tools: prose changes to a capability spec, as `{capability, section, text, change}`. `section` is `Purpose` or the title of another `## ` section (for example `Open questions` or `Roster`); `text` replaces that section's whole body, and `change` is a one-line note (1..=160 characters) that becomes the plan's History line. The edit applies at close after the deltas and the old body goes to the archive's `previous.md`. `Requirements`, `History` and `Removed Requirements` are maintained by requirement changes, not by a section edit, and are refused. Editing spec prose by hand is not an alternative: `team_merge` refuses a worker diff that changes `specs/**/*.md` unless the plan step carries a line `Spec edit: <capability> — <note>`.
- Revising a requirement inside one plan: `plan_update` that adds or modifies a requirement this same plan already added or modified must carry `revised_because` (at least 10 characters, why the earlier version was rejected). At close the versions collapse into one: the first operation wins (added stays added), the last version's text, scenarios and why apply, each earlier version becomes a Decisions line `Superseded during plan <id8>`, and the requirement gets one History line for the plan ending `(revised during plan)`.
- Ownership: `config.yaml` `governed_files` entries may be directory globs (`crates/fg_sim/src/world/creatures/**`). `plan_create` and `plan_update` print an `Ownership warning:` for every file a step names that lies under a configured `source_roots` directory and is owned by no capability and not listed in `ungoverned`; with `strict_ownership: true` the step is refused. Adding the owning capability's `governed_files` entry (and its spec delta) is the fix.
- Write the why for the next reader, not for the reviewer: what breaks without the rule, and which alternative you rejected. A requirement renders in `spec.md` as the SHALL text, then the labelled blocks, then the scenarios:

  ```markdown
  ### Requirement: Settings survive a restart
  The system SHALL persist every changed setting within one second.

  **Why:** A user loses work when a crash discards a change made minutes earlier; writing on every keystroke was rejected as too slow.

  **Decisions:**
  - Debounce writes to 500 ms and flush on window close.

  **History:**
  - 2026-12-03 · modified · plan d834ee41 "Remove Laya from Mnemo" · writes are debounced · [change](../../changes/archive/2026-12-03-d834ee41-remove-laya-from-mnemo/)

  #### Scenario: A slider change survives a restart
  - **WHEN** the user moves a slider
  - **THEN** the value is still set after a restart
  ```

- At close the three blocks are maintained for you: `why` and `decisions` come from the delta (the old ones when the delta leaves them empty), History gains one dated line per change plus the archive link, a removed requirement moves to `## Removed Requirements` with its reason and History, and the replaced block of every modified, removed or renamed requirement is kept in the archive's `specs/<capability>/previous.md`.
- Schemas: the built-in `spec-driven` needs nothing beyond the fields above. A project on a custom schema can require extra artifacts; put each one's markdown in `sections`, keyed by its artifact id. A refusal prints that artifact's template and rules. `team_dispatch` is refused until the schema's `apply` requirements are present.
- Closing: at close the plan's spec changes are merged into `.coding/openspec/specs/<capability>/spec.md`, its prose edits applied, and everything archived under `.coding/openspec/changes/archive/<date>-<slug>/` beside the plan's proposal, design and tasks. The close then commits exactly the written spec files and the archive folder in one commit `spec: close plan <id8> <title>`; a failed commit blocks the close and names the error and the files, and a retried close commits what is still uncommitted. A change that no longer applies to the current spec blocks the close; correct it with `plan_update`, then tick the last step again.
- Drift pass: before anything is written, the merged text of each touched spec is checked for prose the plan contradicts — stale "not built yet" statuses, requirements that contradict the new ones, open questions the plan answered, table rows that changed meaning. Each finding blocks the close. Read them on `plan_show`, fix the prose with a `spec_edits` entry (or an equivalent delta), then resolve it with `plan_spec_finding` `{plan_id, finding_id, status: "fixed"}` — accepted only when the quoted text is gone from the merged spec — or `status: "waived"` with a `reason` of at least 10 characters.
- Backfill and hygiene: `plan_backfill_spec` `{plan_id, spec_deltas, spec_edits?}` records a CLOSED plan that skipped its spec; its History lines say `backfilled <date>; merged in <shas>`, it writes an archive folder ending `-backfill` and commits `spec: backfill plan <id8> <title>`, and its report lists closed plans that are still owed one. `spec_hygiene` prints the full report (unowned files, multi-owned files, capabilities without files, dead entries, uncommitted spec files, open drift findings, plans needing backfill), `plan_list` warns when `.coding/openspec` has uncommitted files, and `team_status` carries the one-line `spec_hygiene` summary when any count is non-zero.

## 3. Confirm

Summarize the plan to the user in a few lines: the steps, the tier each will use, and which run in parallel. For small, clear work, go straight on. For large, ambiguous or costly work, wait for a go-ahead.

## 4. Dispatch

- For each ready step call `team_dispatch` with `plan_id`, `step`, a stable `worker_id`, a `tier` and a task-specific `brief`. The `mnemo-lead` skill covers tiers and briefs.
- If the board refuses a parallel dispatch because two steps share a file, record the contract with `plan_update` `interface` and dispatch again.
- Then start the background waiter as the `mnemo-lead` skill describes, tell the user what is running (worker, step, tier), and end your turn. Do not wait in a loop.

## 5. Keep the plan current

- `plan_update` `decision`: a settled question that workers or a later session must know.
- `plan_update` `interface`: a contract between steps. It is required before two steps touching the same file are in flight.
- `plan_update` `progress`: execution state. Workers do not see it.
- `plan_update` `add_steps`: new work discovered along the way.
- A step ticks itself when a task on it merges and none is still open. Tick only your own steps with `plan_step_done`.
- Record durable knowledge with `memory_write` as it settles during the work — a `SPEC:`/`DECISION:`/`HOW:` title, no plan IDs, branch names or commit hashes. This is a habit, not a gate: write what the repository cannot show, and skip the write if the plan taught nothing durable.
- The plan closes after its last step when the team review passes and its close gates pass, with or without a new durable record. An `implementation` or `bug_fixing` plan that merged a change other than Markdown files closes only after (1) a passing lead check recorded at a tip holding exactly its current landed merges — Mnemo records each passing lead check on every plan whose merges its tip holds and starts the check itself after the merge that leaves a plan waiting only on it; a later merge or revert needs a new pass; `research` plans, plans whose merges changed Markdown files only, plans that merged nothing, and projects with no lead-check command in `.coding/checks.toml` are exempt — and (2) while an external lead is attached, a closing verification recorded after the latest merge with `plan_step_done` (`plan_id` and `closing_verification` of at least 40 characters: which user scenarios and acceptance scenarios were run end to end on the integrated tree and what was seen; `step` may be left out). Passing tests alone are not a verification, and the review report's `## Close gates` section names the lead check's tip and merges and quotes the verification (or their exemptions). While you are the attached lead, a close with no new durable knowledge record since the plan was created — a live `SPEC:`, `DECISION:` or `HOW:` (or `BUG:`) record, amended or superseded counts, plan-scoped notes do not — comes with a nudge naming `memory_write`. The nudge asks only for what the spec, the plan and the code cannot show (a `DECISION:`, a `HOW:` or a `BUG:` root cause) and stays silent for a plan whose spec changes already carry the behaviour and that recorded no decision — a `SPEC:` record is not needed when the plan's spec changes already describe it. A `bug_fixing` plan is exempt — its `BUG:` record is captured automatically at close.
- `plan_abandon` with a reason is the last resort.
