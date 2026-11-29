+++
title = "The external lead misses worker notices (checks done, finished turns) while its waiter runs"
created = "2026-11-27"
+++

Symptom: On 2026-11-27 the Claude Code lead (session 3ee3c3d0) missed at least five notices while it had a `mnemo2-mcp wait --session ...` waiter running in the background. The workers were coverAfter01 finished (last_activity 1795782237192), keepUnmerged01 checks passed (~1795785169063 plus the run), busyFlag01 finished and its checks passed, and docsSkip01 checks passed. The waiter returned "no events after 1800 s" while those events happened, and team_status later showed the workers completed with passing checks, which the lead only found by polling. Over the same period, team_status showed the lead's `since_ms` change twice (1795786158091, then 1795791086416), so the lead was released and re-attached at least twice, presumably by the ten-minute idle release, even with a waiter running. Notices that did arrive came through hook output ('Since your last call', PostToolUse) or a later waiter. The user saw the lead miss notices repeatedly and asked for a fix. · regression test: notices_reach_the_lead_after_an_idle_release_and_reattach

Full record for plan bdcd438c (see .coding/plans/bdcd438c.md for the plan file).

regression test: notices_reach_the_lead_after_an_idle_release_and_reattach · path .coding/plans/bdcd438c.md · branch wt/mnemo @ feafe4ff (unmerged — exists only on this branch)
