+++
title = "Mission control's worker list resyncs on every ledger save (mnemo2://team-changed)"
created = "2026-11-30"
evidence = "Plan b304f4a4 merged at dba7deec. Tests: ledger_save_signals_records_changed (pump.rs); \"a team-changed event resyncs the worker list\" (store/team.changed.test.ts); \"an open request for a worker the window has not loaded yet resyncs and selects it\" (App.openWorker.test.ts), red without the fix."
+++

The window's worker list (mnemo2/src/lib/store/team.ts) reloads through syncTeam(). It does so on TEAM_EVENT_CHANNEL lifecycle events from Mnemo session pumps, and also on "mnemo2://team-changed", which ipc.rs emits whenever a worker-ledger save lands. That signal comes from TeamPersistence.changed, a watch bumped in pump.rs save_workers_now_locked only on Ok. The emits are spaced by a 250 ms pause and debounced by scheduleTeamSync.

This is what makes Claude Code agent workers, which have no pump session, appear and update in mission control. A show-worker request (store/externalLead.ts handleOpenWorkerRequest) for an id the window does not know resyncs once before showing the "not in <project>" notice. Mnemo2 runs one instance per project, each with its own run file in ~/.mnemo/run/mnemo2-<pid>.json, and the helper routes show-worker by --cwd.

Amended 2026-12-03: A ledger save does not mark an agent's transcript growing, so a third trigger exists. While the last snapshot holds a working or fixing worker whose `agents` entry is not finished, syncTeam schedules one more sync after AGENT_POLL_MS (3000 ms). The timer is `agentPollTimer` in mnemo2/src/lib/store/team.ts, cleared by disconnectTeam. Before this, an agent worker's chat stayed empty whenever no other worker was running. Test: "a running agent worker's chat refreshes without any team event" (team.agentPoll.test.ts).
