# merge-gate: text before plan 46d0c91a

### Requirement: A merge notice leads with the board outcome
The lead notice a merge sends SHALL put the step's done line and the plan's closed or cannot-close line before the review summary, and SHALL shorten the review summary to at most 160 characters; the plan's Progress line SHALL keep the full merge outcome.

**Why:** The merge notice opened with an unbounded review summary, so the line saying whether the plan closed or what blocks it fell past the ~500 characters Claude Code's Monitor shows, and the lead had to call plan_show to learn it. Leading with the board outcome and bounding the summary keeps the actionable part visible while the plan's Progress keeps the full record.

**History:**
- 2026-12-08 · added · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · merge notices lead with the board outcome and bound the review summary · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)

#### Scenario: The close is visible
- **WHEN** the last step of a plan merges with a 600-character review summary
- **THEN** the notice's first 500 characters say the step is done and the plan is closed
- **AND** the review line is at most 160 characters plus its label
