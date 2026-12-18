## Decisions

- 2026-12-18: added step 8 (Integration check) because steps 1 and 2 ran in parallel
- 2026-12-18: spec drift d1 fixed: The Purpose edit no longer lists which requirements a lead_run follows; it says only that it follows the requirements that name it, which includes the command-list requirement.
- 2026-12-18: spec drift d2 fixed: The Checks view requirement is modified to cover check runs and lead_runs, with a Lead run scenario.

## Interfaces

- 2026-12-18: Wire shape of `/lead/summary` `lead` (step 2 produces, step 5 consumes): `lead: { check: null | { kind: "worker"|"train"|"lead"|"command", worker_ids: string[], command: string|null, command_number: number|null, commands: number, started_ms: number, output_tail: string, finished: SummaryCommand[] }, queued: number, steps: [...unchanged...], last: null | { kind: same union, worker_ids: string[], result: "passed"|"failed"|"cancelled", started_ms: number, finished_ms: number, duration_ms: number, commands: SummaryCommand[], note: string|null } }` where `SummaryCommand = { command: string, status: "passed"|"failed"|"flaky"|"skipped", duration_ms: number|null }`. `output_tail` holds at most the last 40 lines / 8 KiB.
- 2026-12-18: `CheckRunKind::Command` serializes as `"command"` (step 1 adds it; step 2 serializes kind generically and must not name the variant).
- 2026-12-18: `.coding/checks.toml` `[lead_run] commands = [..]` (step 1 parses and seeds it; step 6 documents it).
- 2026-12-18: Rebuild log `~/.mnemo/logs/rebuild-mnemo2.log`: first line `rebuild:mnemo2: started <ISO>`, last line `rebuild:mnemo2: done` or `rebuild:mnemo2: failed (exit <code>)` (step 3 writes; step 5 reads).
- 2026-12-18: File ownership: step 1 check_activity.rs, check_run.rs, lead_tools.rs, checks.toml; step 2 mcp_server.rs; step 3 scripts/rebuild-mnemo2*.mjs; step 4 hooks.rs, hooks_tests.rs, plugin hooks.json; step 5 the mod folder; step 6 SKILL.md, plugin README, checks docs.
