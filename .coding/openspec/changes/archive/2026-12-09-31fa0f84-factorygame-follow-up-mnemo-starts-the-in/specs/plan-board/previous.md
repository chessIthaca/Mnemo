# plan-board: text before plan 31fa0f84

### Requirement: A passing lead check ticks the Integration check step
When a lead check passes at a tip that contains every merge commit Mnemo still records for an open plan, at least one, and every other step of that plan is done, Mnemo SHALL tick the plan's undone Integration check step with a Progress line naming the lead check and its tip, SHALL try to close the plan, and SHALL say so in the lead check's notice. A failing lead check, a tip missing one of the plan's merges, or another undone step SHALL leave the step open.

**Why:** Mnemo adds an Integration check step whenever steps run in parallel, and the lead then repeats a full check run that Mnemo already did on the combined tree; the FactoryGame lead and this project both hit this on 2026-12-08. A passing lead check on a tip containing every merge of the plan is exactly the combined-result evidence the step asks for. Ticking from a merge train was rejected because a train runs before its members are merged into the lead branch.

**History:**
- 2026-12-08 · added · plan 9d256baa "Lead feedback from FactoryGame: rerun on the lead check, failing tests up front, team_delete, quieter stale-base, early spec conflicts, self-ticking integration step, checks.toml docs" · a passing lead check that covers every merge ticks the Integration check step · [change](../../changes/archive/2026-12-08-9d256baa-lead-feedback-from-factorygame-rerun-on-t/)

#### Scenario: The step ticks itself
- **WHEN** every step but the Integration check is done
- **WHEN** a lead check passes at a tip containing every merge of the plan
- **THEN** the Integration check step is done with a Progress line naming the lead check
- **AND** the plan closes and the notice says so

#### Scenario: A missing merge keeps it open
- **WHEN** a lead check passes at a tip that lacks one of the plan's merges
- **THEN** the Integration check step stays open
