+++
title = "high-risk audits and fixes run on Claude"
created = "2026-11-27"
evidence = "user instruction 2026-11-27: \"do the audit and fix with claude for the high risk\""
+++

The user wants high-risk work audited and fixed by Claude (Opus), not by a Mnemo-model audit alone. Fix workers on the high tier already run as Claude Code agents. Mnemo's team_audit_dispatch still runs the audit on the high tier's Mnemo model (GLM) even after team_resume, and the merge gate needs that audit's id, so: keep the Mnemo audit for the gate, and also run an independent read-only Claude Opus audit (Agent tool, given the plan and the diff only, never the worker's summary). Adjudicate both in team_review's audit_adjudication, and route any real finding from either back to the Claude fix worker.
