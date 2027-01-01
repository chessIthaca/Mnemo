---
name: mnemo-review
description: Review a finished Mnemo2 worker thoroughly and merge it. Use only in a Mnemo2 project, when a worker has finished its turn (a "finished its turn" notice) and the Mnemo tools (team_check, team_review, team_merge) are available.
when_to_use: A Mnemo notice says a worker finished its turn or its audit, the user asks to review or merge a worker, or findings need closing.
---

# Reviewing a Mnemo2 worker

The review is yours; the worker's summary is a claim, not evidence. The merge gate demands a review of the exact current tip with substantive evidence, so work in this order.

## 1. Orient

- `team_status` with the exact `worker_id` from the notice. Note `status`, `branch`, `worktree`, `plan_id` and step, any open findings and recorded checks; `review_risk` shows only when it is high. A worker is reviewable when it is idle (completed or in review). If it is still working, wait for its notice.
- A worker whose `model` is `claude-code/<model>` runs as a Claude Code agent and has no Mnemo session. Review it the same way, but Mnemo2 does not see the agent's own check runs: start `team_run_checks` or run them yourself. For a fix larger than `review_fix`, call `team_route_fix`, and send the `continue_agent` message to the agent with `SendMessage`. Mnemo finishes the worker when the agent ends, and the "finished its turn" notice follows; then check and review the new tip. Call `team_agent_done` only to mark a run failed or to give a fuller report.
- A `stale_base` count means the lead branch has commits the worker's branch lacks. `team_check` and `team_merge` add a `stale base:` line, and `team_status` its `hint`, only when one of those commits changes a file the worker also changes (`stale_overlap` names it) or when Git could not compare the branches. If the change or its checks depend on them, merge the lead branch in with `team_integrate` before you check and review; a lead change to other files shows only as the count, and the lead check after the merge covers it.
- `plan_show` for the plan, once, with the worker's `step`: it prints that step in full with the decisions and the interfaces, and they are the intent you review against. The answer is short and its last line names the parts it left out; ask for those with `include`.

## 2. Read the diff unanchored

Before reading the worker's own summary, read the change from the project root with read-only git:

- `git log --oneline <lead-branch>..<branch>` and `git diff <lead-branch>...<branch> --stat`, then the full diff.
- Open the changed files in the worker's `worktree`, not only the hunks, when a change depends on its surroundings.
- Do not edit anything in the worktree. It must stay clean, and any commit moves the tip and invalidates checks and review.

Look for:

- Intent: does the diff do what the step and the plan say, and nothing more? Flag changes outside the step's files.
- Execution path: trace the new code from its entry point to its effect. Look for unreachable code, wrong defaults, missing error handling, and edge cases the brief mentioned.
- Integration: callers, exports, signatures and data shapes against the plan's interfaces and the neighbouring code. Compare what other merged workers changed.
- Test quality: do the tests exercise the new behaviour, would they fail without the change, and do they cover the failure paths? A passing test count alone is not a review. For a `bug_fixing` plan, check the regression test recorded on the plan by name: it must reproduce the defect without the fix and pass with it.
- Hygiene: leftover debug code, stray files, secrets, formatting churn, commented-out code, dependency changes nobody asked for.

## 3. Run the checks

Run the verification commands from the plan and the brief inside the worker's `worktree`, so the exact tip is tested. Add the project's usual build, test and lint commands when the brief did not name them.

Checks the worker ran from `.coding/checks.toml` on its final tree arrive already recorded (their detail says so); do not rerun them unless you doubt them. `team_run_checks` has Mnemo run the worker-scope checks.toml commands in the worker's checkout and record the results on that tip, with a notice when it is done; a review with no open findings starts it on its own for any command still missing. During a fix round the worker runs only the narrowest tests that cover its fix, so the full checks run once, at the reviewed tip. Workers record checks with `run_checks`, which runs every check in one call and records the passing ones. Record each command you really ran with `team_check`: a short `name` (for example "cargo test"), `status` passed or failed, and the relevant output in `detail`. Never record a command you did not run. A failed check goes in as failed, and its failure becomes a finding or goes back to the worker. Checks belong to the tip; after any new commit run them again.

Mnemo2 runs two proofs itself, so you do not have to take them on trust. After a `bug_fixing` worker's turn whose diff adds the plan's `regression_test`, it reverses only the change's source hunks, runs that test again and records the outcome: the check `regression test fails without the fix` when the test fails without the fix, the finding `regression-not-red` (high) when it still passes, or `regression-proof-inconclusive` when the run could not decide. For a high-risk worker it also reports the changed lines no test catches as `No test catches: ...` findings when `[mutation]` is configured and its `auto` is not false; with `auto = false` Mnemo2 never runs that check by itself, and you run `team_mutation_check` only for critical changes. An automatic mutation run is skipped when this session already mutated that tip or the change touches only test files, and a missing mutation tool arrives once as a notice, not as a worker error. Both results arrive as checks and findings like any other; `team_prove_regression` and `team_mutation_check` rerun them on demand, and the merge gate refuses a bug fix whose regression test has not been proven red at the tip being merged — the only waiver is a proof finding resolved `wontfix` with a written reason; a finding closed `fixed` never waives.

If the change is user-visible, exercise it as well (run it, call it, open it) and say so in the evidence.

Afterwards run `git status` in the worktree. If the checks left tracked changes (formatters, generated files, lockfiles), the merge will refuse the dirty worktree: route a fix to the worker with `team_route_fix` or tell it with `team_message`. Do not commit or clean them up yourself.

## 4. Record the review

`team_review` with:

- `summary`: your verdict in a few sentences.
- `findings`: the complete list. Each has `title`, `detail` (why it matters), `file`, `line` and `severity` high or low. Open findings block the merge regardless of severity, so do not use findings for taste; use them for things that must change. Reuse the same ids when re-reviewing.

Give each finding a `category` (a short kebab-case kind such as `vacuous-test`, reused across reviews) and `enforce`: where the mistake could be stopped for good (`code`, `build`, `test`, or `review` if only a person can judge it). Mnemo2 counts categories across workers and proposes a guard as a backlog item when one keeps coming back. A recurring finding is a sign the lesson belongs in the code or the build, not in another review.

- `evidence`: `unanchored_pass` true, plus your own substantive `intent`, `execution`, `integration`, `test_quality` and `residual_risk`. These are what you checked and what you accept, not a paraphrase of the worker's summary. A light change needs only `unanchored_pass` and `intent` (below). Send every field the light rule does not exempt in this first review of a tip: a second review for a missing field costs a round trip.

A change is light when it is not high risk and either it changes at most 60 lines in total, or every changed file is Markdown (`.md`) or a test file (a `tests` folder, or `.test.`, `.spec.`, `_test.` or `_tests.` in the file name). A test module inside a normal source file does not make it a test file. Mnemo2 decides from the diff, and the `team_review` result says whether the light or the full rule applied. A light review still reads the whole diff and records at least one check; only the four other evidence fields become optional.

## 5. Close findings

- Tiny and exact: `review_fix`. Then re-run the checks and re-review, since it moves the tip.
- Larger: `team_route_fix`. Wait for the worker's next "finished its turn" notice, review the delta, and `team_review` again; with no finding left open, the review starts the full checks itself. You may call `team_merge` at once: it queues behind that check run and its result arrives as a notice. A `team_route_fix` called while a check run or proof holds the worker queues the same way.
- Verified fixed without moving the tip, or deliberately not changed: `team_resolve_finding` with `fixed` plus evidence, or `wontfix` plus a written justification.

## 6. Independent audit when the risk is high

Do this when the step was dispatched with `review_risk` "high", or when the change touches shared contracts, persistence, concurrency, security, or is large and cross-cutting. Use `team_audit_dispatch` on the idle worker at its final tip. The High-risk work section in the `mnemo-lead` skill's `references/merge-gates.md` describes the audit and its adjudication. Wait for the audit's own notice, weigh each of its findings, and link it in the next `team_review` through `evidence.independent_reviewer_id` and a written `evidence.audit_adjudication`. A fix moves the tip and makes the audit stale.

## 7. Merge

When the review is current, no finding is open and all checks passed on the current tip, call `team_merge`. The lead checkout must be clean and on a non-main branch. If Mnemo's check run for this tip or the regression proof is still running, the call answers `queued: ...` instead of refusing; the same gates run when that run ends, and the merge or the refusal arrives as a notice, so never retry or poll it. Afterwards:

- Read the board notice about the step (done, plan closed, or cannot close yet) and `plan_show` if it needs attention. A "cannot close yet" can be the knowledge gate: record the durable learning (next section), then tick the last step again with `plan_step_done`.
- Spec gates in `team_merge`. A diff that edits `.coding/openspec/specs/**/*.md` is refused unless its plan step carries a line `Spec edit: <capability> — <note>`; prefer `plan_update` `spec_edits` in the first place. A plan with no spec impact whose diff adds public types or fields, a save-format version line or keys to a configured data file is refused until the call carries `spec_impact_reason` (at least 20 characters), which is recorded as a plan decision — read the signal list in the refusal and give a real reason. Files owned by no capability come back as warnings; name them to the user and fix the ownership map when the work belongs to a capability. After a clean merge, the close notice prints the spec changes in plain words, the close's `Spec commit <sha>`, and any drift finding that still blocks the close — resolve those with `plan_spec_finding` (`status` `fixed` once the quoted text is gone from the merged spec, or `waived` with a reason of at least 10 characters) before ticking the last step again.
- After a merge that other open work depends on, run the project's tests on the lead branch before dispatching dependents.
- After parallel steps, the "Integration check" step needs no call from you: the merge that leaves it as the plan's only undone step starts the lead check itself, and a pass ticks the step and tries the close. The lead check is required for every `implementation` or `bug_fixing` plan that merged a change other than Markdown files, in parallel or not: Mnemo records each passing lead check on every plan whose merges its tip holds; `research` plans, plans whose merges changed Markdown files only, plans that merged nothing, and projects with no lead-check command in `.coding/checks.toml` are exempt. When the notice says the check could not start (or another was already running and no pass followed), run `team_run_checks` with no `worker_id` on the combined result. While you are the attached lead, also record the closing verification after the latest merge with `plan_step_done` (`plan_id` and `closing_verification` of at least 40 characters: which user scenarios and acceptance scenarios you ran end to end on the integrated tree and what you saw; `step` may be left out) — passing tests alone are not a verification. The plan closes when both gates are in, whichever comes last; the review report's `## Close gates` section names the lead check's tip and merges and quotes the verification (or their exemptions).
- If the merge makes things worse and has not reached `main`, `team_revert_merge`.
- Leave the worker's branch and checkout alone: `team_merge` deletes the branch after a clean merge. If `team_status` shows an `error` starting with "merged, but", tell the user; Mnemo2 retries it at the next merge and at its next start.
- A conflict is not auto-resolved. See the Review and merge cycle in the `mnemo-lead` skill's `references/merge-gates.md`.

Finish with a short report to the user: what merged, what the checks showed, what you decided about findings, and what is still running. If more workers are active, make sure one background waiter is running.

## 8. Record what the work established

After each merge, write what the work taught the project to Mnemo's memory, not only to the user — the `team_merge` result ends with one memory line (the nudge, or a reminder):

- `memory_write` the durable facts with a typed title: `SPEC:` how the feature now works, `DECISION:` a choice and its rationale, `HOW:` a recurring workflow. Keep each record compact and pointer-first, and leave out plan IDs, branch names and commit hashes — a record carrying them is a plan-scoped note, retired at plan close, and does not count as durable knowledge.
- While you are the attached lead, the knowledge nudge never blocks an `implementation` or `research` plan: its close result nudges you when no durable record was written, amended or superseded since the plan was created — so record what the repository cannot show with the merge, and skip the write if the work taught nothing durable. The nudge asks only for a `DECISION:`, a `HOW:` or a `BUG:` root cause the spec, the plan and the code cannot show, and stays silent for a plan whose spec changes already carry the behaviour and that recorded no decision. A `bug_fixing` plan captures its `BUG:` record automatically at close; check that the captured record tells the truth (symptom, root cause, fix, regression test) and `memory_update` it if it does not.
- A merge that makes a stored fact wrong calls for `memory_supersede`, never a second live record. `memory_update` refines a still-current record; `memory_amend` appends a dated amendment.
