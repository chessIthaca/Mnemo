+++
title = "An agent worker waiting on its own long background command is finished after 10 silent minutes"
created = "2026-11-27"
+++

Symptom: On 2026-11-27, auditGaps01 (Claude Code agent a9ff506f6edcca5a5) was marked finished with the report "The runtime module, team:: plus audit/gate/claim filters, and clippy are running in the background." It was still working: it had started background Bash command b8hmax7lr (cargo tests over 10 minutes) whose task-notification had not arrived. Cause: agent_watch.rs look() finishes a run without a hand-back when meta finished && the transcript grew in this run && silent >= STALL_MS (10 min since the last transcript write or the run start). A Claude Code agent that waits on its own background command writes nothing while it waits, and the meta file has no field saying so (it only has finished: true). The transcript shows it, though: the assistant's Bash/PowerShell tool_use with "run_in_background":true, a tool_result "Command running in background with ID: <id>", and later a user message carrying a task-notification with <task-id><id></task-id> when the command ends. · regression test: an_agent_waiting_on_its_background_command_is_not_finished_by_silence

Full record for plan dee24fb0 (see .coding/plans/dee24fb0.md for the plan file).

regression test: an_agent_waiting_on_its_background_command_is_not_finished_by_silence · path .coding/plans/dee24fb0.md · branch wt/mnemo @ 9118a4fb (unmerged — exists only on this branch)
