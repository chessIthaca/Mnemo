+++
title = "npm/npx checks on this Windows machine and stale vitest caches in worker checkouts"
created = "2026-11-30"
evidence = "2026-11-30: Get-ExecutionPolicy -List showed all scopes Undefined. The npm checks failed with npm.ps1 errors in Mnemo check runs and passed through bash. pool-4 LeadChat failed until <pool-4>/node_modules/.vitest-cache was removed, and the same commit passed in a clean worktree."
+++

Mnemo runs .coding/checks.toml commands through PowerShell. With every execution policy Undefined, PowerShell resolves npm and npx to npm.ps1 and npx.ps1 and refuses them ("running scripts is disabled"). Both the npm checks and the automatic regression proof (npx vitest) then fail in about 1 s.

Workaround until the policy is set (Set-ExecutionPolicy -Scope CurrentUser RemoteSigned):
- Run `npm test --workspace mnemo2` and `npm run check --workspace mnemo2` through bash in the worker's checkout, and record them with team_check.
- Prove the regression test by hand: a temp worktree at the tip with the fix file restored to the base.

A worker checkout whose root node_modules holds a stale .vitest-cache makes jsdom fail with "Could not parse CSS stylesheet", which breaks the LeadChat computed-style tests. Remove that root node_modules leftover; the code is not at fault.

Amended 2026-11-30: Resolved: the user set `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned`. A fresh `powershell.exe -NoProfile` now runs npm and npx (11.20.0), and Mnemo's own check run for sweepConfig04 passed `npm test` and `npm run check`. The bash workaround is only needed again if the policy is reset. The stale root .vitest-cache note still applies.
