## MODIFIED Requirements

### Requirement: Pools return to the ladder's workers when no worker needs them
A pool checkout held by an audit that has reported, or by a stopped or failed worker whose plan step is done, SHALL be released with its build output kept, so a later dispatch on any tier can reuse it warm. A pool checkout that no worker record holds but that is still on a Mnemo agent branch SHALL be given back the same way, before the next pool is handed out and when idle pools are trimmed, once it has had no Git activity for an hour and has no uncommitted work; its branch SHALL be kept. Such a pool with uncommitted work SHALL be left as it is and named to the lead once.

**Why:** A pool checkout is expensive to warm (a full cargo build), and any later worker of any tier can reuse it. Holding it after an audit has reported, or after a stopped worker's step is done, starves the next dispatch, and discarding its build output throws away the work the pool exists for. A pool whose record was lost in a crash or with the ledger used to stay on its old branch forever. After the 2026-12-08 crash, three pools (119 GB) sat unused while every new worker built a cold pool, and a deleted cold pool broke the shared compile cache's temp folder. Reclaiming keeps the branch, so nothing is lost. The hour of Git silence protects an agent worker that outlived its record, and uncommitted work is never discarded without the lead.

**Decisions:**
- Reclaim only detaches HEAD; the branch is never deleted or moved, so its commits stay reachable.
- Git activity is read from the worktree's own HEAD and HEAD reflog, not its index, because Mnemo's own status calls can rewrite the index.
- A dirty orphan is reported to the lead once per pool and branch, never cleaned automatically.

#### Scenario: Reported audit
- **WHEN** an audit worker delivers its report
- **THEN** its pool is released and its record keeps the report

#### Scenario: An orphaned pool is reused
- **WHEN** a clean pool on a wt/agent- branch that no record holds has been idle for an hour and a worker is dispatched
- **THEN** the worker gets that pool warm
- **AND** the old branch still exists

#### Scenario: An orphaned pool with work
- **WHEN** such a pool has uncommitted changes
- **THEN** it is left as it is
- **AND** the lead gets one notice naming the pool and the branch

#### Scenario: A recently used orphan
- **WHEN** the pool's HEAD or HEAD reflog changed less than an hour ago
- **THEN** it is not reclaimed

