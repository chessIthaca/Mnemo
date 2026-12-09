# tier-ladder: text before plan 319d02dd

### Requirement: Pools return to the ladder's workers when no worker needs them
A pool checkout held by an audit that has reported, or by a stopped or failed worker whose plan step is done, SHALL be released with its build output kept, so a later dispatch on any tier can reuse it warm.

**Why:** A pool checkout is expensive to warm — a full cargo build — and it sits on a branch any later worker of any tier can reuse. Holding it after an audit has reported, or after a stopped worker's step is done, starves the next dispatch, while discarding its build output throws away the work the pool exists for. So the checkout is released with its target folder intact, ready for the next warm dispatch.

**History:**
- 2026-11-23 · added · plan 4d920eec "Claude Code agents run in warm Mnemo pools through Claude's own worktree…" · A pool checkout held by an audit that has reported, or by a stopped or failed worker whose plan step is done, SHALL be… · [change](../../changes/archive/2026-11-23-4d920eec-claude-code-agents-run-in-warm-mnemo-pool/)

#### Scenario: Reported audit
- **WHEN** an audit worker delivers its report
- **THEN** its pool is released and its record keeps the report
