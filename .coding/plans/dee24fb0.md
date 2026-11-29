# Plan: An agent worker waiting on its own long background command is finished after 10 silent minutes

## Goal
An agent worker whose own background commands are still pending is never finished by the silence fallback; it finishes on its hand-back, or by the fallback only once no background command it started is pending (with a long safety cap).

## Kind
bug_fixing

## Context
Code: src-tauri/src/mnemo2/team/agent_watch.rs: Observed (handback_at, run_floor, offset), read_line (parses each transcript line; it already spots SubagentHandback via agent_log::handback_message), look() (~760-800: meta_done, grown, silent, finished, stalled), STALL_MS (10 min). src-tauri/src/mnemo2/team/agent_log.rs has the transcript parsing helpers. Transcript facts (verified in .claude/projects/D--Mnemo/<session>/subagents/agent-a9ff506f6edcca5a5.jsonl): a background start is an assistant tool_use whose input has "run_in_background": true; its tool_result text contains "running in background with ID: <id>" (ids are lowercase alphanumerics); its end arrives as a later user message whose text contains "<task-id><id></task-id>" (a task-notification). Fix (decided): in read_line, record pending background ids (add on the tool_result "running in background with ID: <id>", remove on a "<task-id><id></task-id>" in a later line), kept on Observed and reset with reset_reading; count only ids started in the current run (offset > run_floor). In look(), while any pending id exists, the silence fallback does not finish the run and does not report a stall; instead the fallback applies only once nothing is pending. Add a safety cap: a background id pending longer than BACKGROUND_CAP_MS (2 h) no longer blocks (so a lost notification cannot keep a worker working forever), and the stall notice then fires as today. Hand-back still finishes immediately regardless. Regression test: `an_agent_waiting_on_its_background_command_is_not_finished_by_silence` in src-tauri/src/mnemo2/team/tests.rs next to the hand-back tests: a JSONL fixture with a background start and no notification, meta finished, transcript silent past STALL_MS (injected clock): the worker stays working; then append the task-notification line and let it stay silent past STALL_MS: it finishes by the fallback. It fails on today's code. Also `a_lost_background_notification_stops_blocking_after_the_cap`. Verification: cargo test -p mnemo-app --features mnemo2 --lib (agent, handback, stall filters), clippy -p mnemo-app --features mnemo2 --all-targets.

## Acceptance scenarios
- A Claude Code agent worker running a background command longer than 10 minutes stays working until it hands back, instead of being finished with a fragment report.

## Steps
- [x] 1. **Keep an agent worker with pending background commands from being finished by silence.** Files: src-tauri/src/mnemo2/team/agent_watch.rs (Observed, read_line, look), src-tauri/src/mnemo2/team/agent_log.rs if a parsing helper belongs there, tests in src-tauri/src/mnemo2/team/tests.rs. Implement the decided fix in the plan context. Write the regression test first with a JSONL fixture copied in shape from a real transcript line (read one from the file named in the context; copy the shape, not the text) and show it red. Done: the two named tests and the existing hand-back/stall tests pass, clippy clean, one break (ignore pending ids) turns the regression test red.

## Bug
On 2026-11-27, auditGaps01 (Claude Code agent a9ff506f6edcca5a5) was marked finished with the report "The runtime module, team:: plus audit/gate/claim filters, and clippy are running in the background." It was still working: it had started background Bash command b8hmax7lr (cargo tests over 10 minutes) whose task-notification had not arrived. Cause: agent_watch.rs look() finishes a run without a hand-back when meta finished && the transcript grew in this run && silent >= STALL_MS (10 min since the last transcript write or the run start). A Claude Code agent that waits on its own background command writes nothing while it waits, and the meta file has no field saying so (it only has finished: true). The transcript shows it, though: the assistant's Bash/PowerShell tool_use with "run_in_background":true, a tool_result "Command running in background with ID: <id>", and later a user message carrying a task-notification with <task-id><id></task-id> when the command ends.

## Regression test
an_agent_waiting_on_its_background_command_is_not_finished_by_silence

## Decisions
- 2026-11-27: no spec impact: Refines how Mnemo tells 'waiting on its own background work' apart from 'ended without a hand-back', which the external-lead requirement already demands; the stall-window fallback stays for agents with nothing pending.

## Progress
- 2026-11-27 step 1 done: step 1 merged: bgPending01 (bgPending01) on deepseek-v4.1-flash:1017, merge commit 9118a4fb; review: An agent worker that waits on its own background command is no longer finished, or reported stalled, by the 10-minute silence fallback. The watcher tracks background ids started in the current run (from a tool_result saying 'running in background with ID: <id>') and drops each when its <task-id> notification appears. While one is pending, the fallback and the stall notice wait, capped at BACKGROUND_CAP_MS (2 h) so a lost notification cannot hold a worker forever. A hand-back still finishes the worker at once.
